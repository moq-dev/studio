//! The RTMP and WHIP servers a stream goes out on beside its relays.
//!
//! They read the program from a broadcast of the studio's own, on an origin no
//! relay carries: one video track for each distinct [`Encode`] among them,
//! whatever the relays' bandwidth, and one sound track per requested codec.
//! [`moq_egress`] sends each server the tracks it takes, so one that drops or
//! stalls never touches another, nor the relays.
//!
//! A thread of its own follows the list of servers for as long as the stream is
//! on air, since opening an encoder blocks. An encoder opens for the first
//! server with its settings and ends with the last, and encodes only while one
//! reads it.

use std::collections::HashMap;
use std::sync::OnceLock;

use moq_egress::{Dialer, Egress, Endpoint, Target};
use moq_mux::select;
use tokio::sync::watch;

use super::*;
use crate::destinations::Id;
use crate::health::Sending;
use crate::sharing::{AudioCodec, MAX_KEYFRAME, Sharing};

/// How long the servers' broadcast keeps what it carried: as far back as the
/// keyframe a server joins at, rather than the half minute an origin keeps for
/// viewers catching up, which no server does.
const CACHE: Duration = MAX_KEYFRAME;

/// A server to send the program to.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
	pub id: Id,
	pub name: String,
	/// How it takes the program.
	pub encode: Encode,
	pub audio: AudioCodec,
	/// Where it is, with nothing secret in it.
	pub url: url::Url,
	/// Where to publish, or why there is nowhere to.
	pub endpoint: Result<Endpoint, NoEndpoint>,
}

/// Why a server cannot be published to.
#[derive(Clone, Debug, PartialEq)]
pub enum NoEndpoint {
	/// It has no key, or its address is not one.
	Invalid(String),
	/// Its key could not be read now, as while the credential store is locked,
	/// which says nothing of whether it is still the same.
	Unread(String),
}

impl std::fmt::Display for NoEndpoint {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let (Self::Invalid(why) | Self::Unread(why)) = self;
		f.write_str(why)
	}
}

/// Set `config`, for a picture of `encode`'s size, to encode as it asks.
pub(super) fn configure(config: &mut moq_video::encode::Config, encode: &Encode) {
	config.codec = encode.codec.into();
	config.bitrate = Some(encode.rate());
	config.join = encode.keyframe;
	if encode.constant {
		// The rate control spends its whole bitrate once nothing stops it from
		// coding an easy picture finer.
		config.qp = moq_video::encode::Qp::default().with_min(0);
	}
	if encode.codec == crate::sharing::Codec::Av1 {
		// AV1 cannot crop, so an encoder that codes whole blocks takes the
		// nearest size it can.
		config.resize = Some(Default::default());
	}
}

/// What sending a stream takes from the engine.
pub(super) struct Origin {
	pub gpu: Gpu,
	pub stats: Arc<Stats>,
	pub clock: moq_mux::Clock,
	/// Where the program clock started on `clock`.
	pub epoch: Duration,
	/// The program's sound.
	pub audio: mix::Pick,
	pub shown: Shown,
}

/// What of the show decides how each server is sent it, which can change on air.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
	/// How often the program is drawn, which no server is sent more often than.
	pub framerate: u32,
	/// Whether the show has a picture [taller than wide](Collection::is_tall).
	pub portrait: bool,
}

/// The servers a stream on air goes out on.
pub(super) struct Outputs {
	/// Which it should; dropping it ends them.
	want: watch::Sender<Vec<Output>>,
	rows: Rows,
	/// Sent once they have ended.
	ended: tokio::sync::oneshot::Receiver<()>,
}

/// Each server in order, which only the worker changes.
type Rows = Arc<Mutex<Vec<Row>>>;

/// One server, and how sending to it is going.
struct Row {
	output: Output,
	/// How it is encoded: as it asks, at the program's own rate at most.
	encode: Encode,
	progress: Progress,
}

enum Progress {
	/// The show has no portrait picture to send it.
	Waiting,
	/// Its encoder is about to open.
	Opening,
	Sending {
		destination: moq_egress::Destination,
		/// How its encoder is doing.
		video: Arc<VideoStats>,
		audio_error: Arc<OnceLock<String>>,
	},
	Failed(String),
}

impl Row {
	fn sending(&self) -> Sending {
		use moq_egress::State;
		match &self.progress {
			Progress::Waiting => Sending::Waiting,
			Progress::Opening => Sending::Connecting,
			Progress::Failed(why) => Sending::Failed(why.clone()),
			Progress::Sending {
				destination,
				video,
				audio_error,
			} => match (
				audio_error.get().cloned().or_else(|| failure(video)),
				destination.state(),
			) {
				(Some(why), _) => Sending::Failed(why),
				(None, State::Live) => Sending::Live,
				(None, State::Retrying { error }) => Sending::Retrying(error.to_string()),
				(None, State::Failed { error }) => Sending::Failed(format!(
					"the server refused the stream, so check its address and key ({error})"
				)),
				(None, _) => Sending::Connecting,
			},
		}
	}

	/// Whether it goes on as it is for `next`, encoded as `encode`. One that
	/// failed is always tried again.
	fn serves(&self, next: &Output, encode: Encode, portrait: bool) -> bool {
		let shown = portrait || encode.format == moq_scene::Format::Landscape;
		shown
			&& self.encode == encode
			&& self.output.audio == next.audio
			&& self.output.endpoint == next.endpoint
			&& matches!(self.progress, Progress::Sending { .. })
			&& !matches!(self.sending(), Sending::Failed(_))
	}
}

/// Why a server's encoder stopped, if it did.
fn failure(video: &VideoStats) -> Option<String> {
	video.renditions[Role::Sent as usize].error().or_else(|| video.error())
}

impl Outputs {
	/// Start sending to `outputs`, with what the program clock feeds from now
	/// on.
	///
	/// Call inside the tokio runtime that serves the servers' connections.
	pub fn start(origin: Origin, outputs: Vec<Output>) -> (Self, Arc<Feeding>) {
		let feeding = Arc::new(Feeding {
			encoders: Mutex::default(),
			shown: watch::Sender::new(origin.shown),
		});
		let rows = Rows::default();
		let (want, wanted) = watch::channel(outputs);
		let (done, ended) = tokio::sync::oneshot::channel();
		let worker = Worker {
			origin,
			feeding: feeding.clone(),
			rows: rows.clone(),
			broadcast: None,
			retired: Vec::new(),
		};
		let runtime = tokio::runtime::Handle::current();
		let spawned = std::thread::Builder::new().name("destinations".into()).spawn(move || {
			runtime.block_on(worker.run(wanted));
			let _ = done.send(());
		});
		if let Err(err) = spawned {
			tracing::error!(%err, "cannot send to the destinations");
		}
		(Self { want, rows, ended }, feeding)
	}

	/// Send to `outputs` from now on: one already sent to as it asks goes on
	/// uninterrupted, and one that failed is tried again.
	pub fn set(&self, outputs: Vec<Output>) {
		self.want.send_replace(outputs);
	}

	/// How each is doing.
	pub fn status(&self) -> Vec<health::Destination> {
		let rows = self.rows.lock().unwrap();
		rows.iter()
			.map(|row| {
				let mut status = health::Destination::new(row.output.id.clone(), &row.output.name, row.sending());
				if let Progress::Sending { destination, video, .. } = &row.progress {
					let load = &video.renditions[Role::Sent as usize];
					status.bytes = destination.stats().bytes;
					status.encoded = load.encoded.load(Ordering::Relaxed);
					status.dropped = load.dropped.load(Ordering::Relaxed);
				}
				status
			})
			.collect()
	}

	/// End the broadcast they read, and wait until each has it to its end,
	/// bounded at [`CLOSE`].
	pub async fn finish(self) {
		drop(self.want);
		// Fails only if its thread never started, which left nothing to end.
		let _ = self.ended.await;
	}
}

/// What the program clock feeds the servers' encoders through.
pub(super) struct Feeding {
	encoders: Mutex<Sharing<Encode, Paced>>,
	/// The show as last drawn.
	shown: watch::Sender<Shown>,
}

impl Feeding {
	/// Hand each encoder the picture it takes, of those drawn `framerate` times
	/// a second, this one at `timestamp`.
	pub fn feed(
		&self,
		program: (&wgpu::Texture, u64),
		portrait: Option<(&wgpu::Texture, u64)>,
		framerate: u32,
		timestamp: Option<moq_net::Timestamp>,
	) {
		let shown = Shown {
			framerate,
			portrait: portrait.is_some(),
		};
		self.shown
			.send_if_modified(|was| std::mem::replace(was, shown) != shown);
		let Some((timestamp, at)) = timestamp.and_then(|timestamp| Some((timestamp, timestamp.try_into().ok()?)))
		else {
			return;
		};
		for (encode, paced) in self.encoders.lock().unwrap().iter_mut() {
			let picture = match encode.format {
				moq_scene::Format::Landscape => Some(program),
				moq_scene::Format::Portrait => portrait,
			};
			if let Some((texture, revision)) = picture
				&& paced.pace.due(at)
			{
				paced.line.feed(Some(texture), paced.canvas, Some(timestamp), revision);
			}
		}
	}
}

/// One encoder, handed frames no faster than its settings ask.
struct Paced {
	line: Line,
	/// What the line is told it draws, whatever the canvas, so it never opens
	/// another encoder.
	canvas: Canvas,
	pace: Pace,
	/// Its track in the servers' broadcast.
	track: String,
}

/// Picks frames out of the program's at a lower rate.
struct Pace {
	period: Duration,
	/// When the next frame is due.
	next: Option<Duration>,
}

impl Pace {
	fn new(framerate: u32) -> Self {
		Self {
			period: period(framerate),
			next: None,
		}
	}

	/// Whether the frame drawn `at` is one of its own. The next is counted from
	/// when this one was due rather than drawn, so the rate holds when it does
	/// not divide the program's.
	fn due(&mut self, at: Duration) -> bool {
		// Timestamps round, so a frame a little early is on time.
		let slack = self.period / 8;
		let due = self.next.unwrap_or(at);
		if at + slack < due {
			return false;
		}
		// After a gap, from here, rather than catching up in a burst.
		let from = if at >= due + self.period { at } else { due };
		self.next = Some(from + self.period);
		true
	}
}

/// The broadcast the servers read, open from the first.
struct Broadcast {
	/// Held so it goes on being announced.
	_route: moq_net::origin::Route,
	_origin: moq_net::origin::Producer,
	broadcast: moq_net::broadcast::Producer,
	catalog: moq_scene::publish::Catalog,
	egress: Egress,
	/// Each audio codec requested by a destination, and its encoder.
	audio: HashMap<AudioCodec, Audio>,
}

struct Audio {
	track: String,
	stop: tokio::sync::oneshot::Sender<()>,
	task: tokio::task::JoinHandle<()>,
	error: Arc<OnceLock<String>>,
}

/// Opens and ends encoders as the list of servers changes.
struct Worker {
	origin: Origin,
	feeding: Arc<Feeding>,
	rows: Rows,
	broadcast: Option<Broadcast>,
	/// The encoders ended since, whose sessions the next to open waits to be
	/// closed, since a GPU caps how many it holds.
	retired: Vec<Ended>,
}

impl Worker {
	/// Follow `want` until its sender drops, then end everything.
	async fn run(mut self, mut want: watch::Receiver<Vec<Output>>) {
		let mut shown = self.feeding.shown.subscribe();
		loop {
			let outputs = want.borrow_and_update().clone();
			let now = *shown.borrow_and_update();
			self.reconcile(outputs, now, &want).await;
			tokio::select! {
				changed = want.changed() => if changed.is_err() { break },
				// Never fails, as the worker holds its sender too.
				_ = shown.changed() => {}
			}
		}
		self.finish().await;
	}

	/// Send to `outputs`, and to nothing else, stopping early once `want` has a
	/// newer list or is gone.
	async fn reconcile(&mut self, outputs: Vec<Output>, shown: Shown, want: &watch::Receiver<Vec<Output>>) {
		let Shown { framerate, portrait } = shown;
		let mut before = std::mem::take(&mut *self.rows.lock().unwrap());
		let mut after = Vec::with_capacity(outputs.len());
		// Kept ones first, so an encoder still in use is never ended and opened
		// again for another server that takes it.
		for mut output in outputs {
			if let Err(NoEndpoint::Unread(why)) = &output.endpoint
				&& let Some(row) = before
					.iter()
					.find(|row| row.output.id == output.id && row.output.url == output.url)
				&& row.output.endpoint.is_ok()
			{
				tracing::warn!(name = output.name, why, "sending to a destination with the key it had");
				output.endpoint = row.output.endpoint.clone();
			}
			let encode = output.encode.at(framerate);
			let kept = before
				.iter()
				.position(|row| row.output.id == output.id && row.serves(&output, encode, portrait))
				.map(|index| before.swap_remove(index));
			let progress = match (kept, &output.endpoint, output.audio.unavailable()) {
				(Some(row), _, _) => row.progress,
				(None, Err(why), _) => Progress::Failed(why.to_string()),
				(None, _, Some(why)) => Progress::Failed(why.into()),
				(None, Ok(_), _) if encode.format == moq_scene::Format::Portrait && !portrait => Progress::Waiting,
				// One that failed may be ended below, and open again then.
				(None, Ok(endpoint), _) => match self.join(endpoint, &encode, output.audio) {
					Some(Ok(progress)) => progress,
					Some(Err(_)) | None => Progress::Opening,
				},
			};
			after.push(Row {
				output,
				encode,
				progress,
			});
		}
		let opening: Vec<_> = after
			.iter()
			.enumerate()
			.filter(|(_, row)| matches!(row.progress, Progress::Opening))
			.filter_map(|(index, row)| Some((index, row.output.endpoint.clone().ok()?, row.encode, row.output.audio)))
			.collect();
		*self.rows.lock().unwrap() = after;
		for row in before {
			self.leave(row);
		}

		// Why an encoder would not open, so it is not tried again for the next
		// server that asks for the same.
		let mut refused = HashMap::new();
		for (index, endpoint, encode, audio) in opening {
			if want.has_changed().unwrap_or(true) {
				break;
			}
			let progress = match refused.get(&(encode, audio)) {
				Some(why) => Progress::Failed(String::clone(why)),
				None => match self.open(&endpoint, &encode, audio).await {
					Ok(progress) => progress,
					Err(err) => {
						let why = format!("{err:#}");
						tracing::error!(error = why, "cannot encode for a destination");
						refused.insert((encode, audio), why.clone());
						Progress::Failed(why)
					}
				},
			};
			self.rows.lock().unwrap()[index].progress = progress;
		}
		// A video that failed to open has no use for its audio either.
		if let Some(broadcast) = &mut self.broadcast {
			for codec in AudioCodec::ALL {
				let used = self
					.rows
					.lock()
					.unwrap()
					.iter()
					.any(|row| row.output.audio == codec && matches!(row.progress, Progress::Sending { .. }));
				if !used && let Some(audio) = broadcast.audio.remove(&codec) {
					audio.finish().await;
				}
			}
		}
	}

	/// Send `endpoint` what an encoder open already makes of `encode`, or say
	/// why that one stopped. `None` if none is open.
	fn join(&self, endpoint: &Endpoint, encode: &Encode, codec: AudioCodec) -> Option<anyhow::Result<Progress>> {
		let broadcast = self.broadcast.as_ref()?;
		let audio = broadcast.audio.get(&codec)?;
		if let Some(why) = audio.error.get() {
			return Some(Err(anyhow::anyhow!(why.clone())));
		}
		let mut encoders = self.feeding.encoders.lock().unwrap();
		if let Some(why) = failure(&encoders.get(encode)?.line.renditions.video) {
			return Some(Err(anyhow::anyhow!(why)));
		}
		let paced = encoders.join(encode)?;
		Some(Ok(broadcast.send(endpoint, paced, audio)))
	}

	/// Send `endpoint` the program as `encode` asks, opening its encoder unless
	/// one is open. Fails if that one stopped, as another with the same
	/// settings waits until the servers that took it leave.
	async fn open(&mut self, endpoint: &Endpoint, encode: &Encode, codec: AudioCodec) -> anyhow::Result<Progress> {
		let broadcast = match &mut self.broadcast {
			Some(broadcast) => broadcast,
			None => self
				.broadcast
				.insert(Broadcast::open(&self.origin).context("cannot start the destinations' broadcast")?),
		};
		if broadcast
			.audio
			.get(&codec)
			.is_some_and(|audio| audio.error.get().is_some())
		{
			broadcast.audio.remove(&codec).unwrap().finish().await;
		}
		if !broadcast.audio.contains_key(&codec) {
			let audio = Audio::open(&self.origin, broadcast, codec)
				.with_context(|| format!("cannot open the {} encoder", codec.name()))?;
			broadcast.audio.insert(codec, audio);
		}
		if let Some(joined) = self.join(endpoint, encode, codec) {
			return joined;
		}
		// Their sessions close before another opens.
		for ended in self.retired.drain(..) {
			ended.join();
		}
		let broadcast = self.broadcast.as_ref().expect("opened above");
		let size = encode.size();
		let canvas = Canvas {
			width: size.width,
			height: size.height,
			framerate: encode.framerate,
		};
		let renditions = Renditions {
			gpu: self.origin.gpu.clone(),
			broadcast: broadcast.broadcast.clone(),
			catalog: broadcast.catalog.clone(),
			purpose: Purpose::Sent(*encode),
			bandwidth: bandwidth::Allocator::unlimited(),
			on_demand: true,
			live: false,
			stats: self.origin.stats.clone(),
			video: Arc::default(),
			preference: 0,
		};
		let mut line = Line::new(renditions, canvas, true);
		let opened = line.open_ladder().await;
		let track = line
			.ladder
			.as_ref()
			.and_then(|ladder| ladder.rungs.first())
			.map(|rung| rung.name.clone());
		let (Ok(()), Some(track)) = (&opened, track) else {
			self.retired.push(line.end());
			return Err(opened.err().unwrap_or_else(|| anyhow::anyhow!("no encoder opened")));
		};
		let paced = Paced {
			line,
			canvas,
			pace: Pace::new(encode.framerate),
			track,
		};
		let progress = broadcast.send(endpoint, &paced, &broadcast.audio[&codec]);
		self.feeding.encoders.lock().unwrap().open(*encode, paced);
		Ok(progress)
	}

	/// Stop sending to `row`, ending its encoder with the last that takes it.
	fn leave(&mut self, row: Row) {
		let Progress::Sending { destination, .. } = row.progress else {
			return;
		};
		// Its connection closes before its track ends, so it is not told the
		// stream did.
		drop(destination);
		let left = self.feeding.encoders.lock().unwrap().leave(&row.encode);
		self.retired.extend(left.map(|paced| paced.line.end()));
		self.retired.retain(|ended| !ended.is_finished());
	}

	/// End the broadcast, its encoders' tails first, and give each server until
	/// [`CLOSE`] to take the end.
	async fn finish(mut self) {
		let encoders = self.feeding.encoders.lock().unwrap().take();
		self.retired.extend(encoders.into_iter().map(|paced| paced.line.end()));
		for ended in self.retired.drain(..) {
			ended.join();
		}
		let rows = std::mem::take(&mut *self.rows.lock().unwrap());
		let Some(broadcast) = self.broadcast.take() else {
			return;
		};
		for audio in broadcast.audio.into_values() {
			audio.finish().await;
		}
		// Fails only once the catalog failed, which ended its tracks already.
		let _ = broadcast.catalog.clone().finish();
		let ending = async {
			for row in &rows {
				if let Progress::Sending { destination, .. } = &row.progress {
					destination.closed().await;
				}
			}
		};
		if kio::clock::timeout(CLOSE, ending).await.is_err() {
			tracing::warn!("a destination did not take the stream's end within {CLOSE:?}");
		}
	}
}

impl Broadcast {
	fn open(origin: &Origin) -> anyhow::Result<Self> {
		let mut config = moq_net::origin::Config::default();
		config.pool = moq_net::cache::Pool::new(moq_net::cache::Config::default().with_expiry(CACHE));
		let local = moq_tokio::origin::spawn_config(config);
		let route = local.route("destinations", moq_net::origin::RouteOptions::hidden())?;
		route.announce()?;
		let mut broadcast = route.broadcast().clone();
		let config = moq_mux::catalog::Config::default()
			.with_catalog(Default::default())
			.with_clock(origin.clock.clone());
		let catalog = moq_scene::publish::Catalog::new(&mut broadcast, config)?;
		let dialer = Dialer::new(moq_egress::Config::default())?;
		let egress = Egress::new(&dialer, local.consume(), broadcast.consume())?;
		Ok(Self {
			_route: route,
			_origin: local,
			broadcast,
			catalog,
			egress,
			audio: HashMap::new(),
		})
	}

	/// Send `endpoint` what `paced` encodes, and the sound.
	fn send(&self, endpoint: &Endpoint, paced: &Paced, audio: &Audio) -> Progress {
		let renditions = select::Broadcast::default()
			.video(select::Video::default().name(&paced.track))
			.audio(select::Audio::default().name(&audio.track));
		Progress::Sending {
			destination: self
				.egress
				.add(Target::new(endpoint.clone()).with_renditions(renditions)),
			video: paced.line.renditions.video.clone(),
			audio_error: audio.error.clone(),
		}
	}
}

impl Audio {
	fn open(origin: &Origin, broadcast: &Broadcast, codec: AudioCodec) -> anyhow::Result<Self> {
		if let Some(why) = codec.unavailable() {
			anyhow::bail!(why);
		}
		let (input, options) = mix_options(codec.into());
		let rate = input.sample_rate;
		let mut audio =
			moq_audio::encode::Producer::new(&broadcast.broadcast, broadcast.catalog.clone(), input, &options)?;
		let track = audio.track_name().to_string();
		let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
		let (mut follow, epoch) = (origin.audio.follow(), origin.epoch);
		let error = Arc::new(OnceLock::new());
		let failed = error.clone();
		let task = tokio::spawn(async move {
			let encoded = tokio::select! {
				encoded = mix::encode(&mut follow, &mut audio, epoch, rate) => encoded,
				_ = stopped => Ok(()),
			};
			let result: anyhow::Result<()> = match encoded {
				Ok(()) => audio.finish().map(|_| ()).map_err(Into::into),
				Err(err) => Err(err),
			};
			if let Err(err) = result {
				let why = format!("the {} encoder stopped: {err:#}", codec.name());
				tracing::error!(error = why);
				let _ = failed.set(why);
			}
		});
		Ok(Self {
			track,
			stop,
			task,
			error,
		})
	}

	async fn finish(self) {
		drop(self.stop);
		if self.task.await.is_err() {
			tracing::error!("the destinations' audio panicked");
		}
	}
}

#[cfg(test)]
mod test;
