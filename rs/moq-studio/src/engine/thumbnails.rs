//! Small pictures of single scenes and sources for the producer page. One is
//! drawn only while someone keeps asking for it, so an unwatched one costs
//! nothing and an unplaced guest is decoded only while a producer looks at them.

use super::program::ProgramEvent;
use super::program::RenderLoop;
use super::render::encode_preview;
use super::*;

/// How long one stays drawn after the last request: past a client asking once a second.
pub(super) const LINGER: Duration = Duration::from_secs(2);
/// Sharp enough for a card on a high density display, at a rate that reads as live.
const DETAIL: Detail = Detail { side: 384, rate: 5 };

type Reply = oneshot::Sender<anyhow::Result<CommandResult>>;

/// Keyed by what each shows, so requests for the same one share a picture.
#[derive(Default)]
pub(super) struct Thumbnails {
	read_cache: Arc<Mutex<ReadCache>>,
	waiting: BTreeMap<Thumbnail, Vec<Reply>>,
	inflight: BTreeSet<Thumbnail>,
}

impl Thumbnails {
	pub fn new(read_cache: Arc<Mutex<ReadCache>>) -> Self {
		Self {
			read_cache,
			waiting: BTreeMap::new(),
			inflight: BTreeSet::new(),
		}
	}

	/// What to draw at `now`.
	pub fn shown(&mut self, now: Instant) -> Vec<(Thumbnail, Detail)> {
		self.read_cache
			.lock()
			.unwrap()
			.shown(now)
			.into_iter()
			.map(|thumbnail| (thumbnail, DETAIL))
			.collect()
	}

	/// Tell everyone waiting that nothing could be drawn.
	pub fn fail(&mut self, error: &moq_scene::Error) {
		self.inflight.clear();
		for reply in std::mem::take(&mut self.waiting).into_values().flatten() {
			let _ = reply.send(Err(anyhow::anyhow!("cannot draw a thumbnail: {error}")));
		}
	}

	pub fn finished(&mut self, thumbnail: &Thumbnail) {
		self.inflight.remove(thumbnail);
	}

	pub fn take_waiting(&mut self, thumbnail: &Thumbnail) -> Vec<Reply> {
		self.waiting.remove(thumbnail).unwrap_or_default()
	}

	#[cfg(test)]
	pub fn waiting_len(&self) -> usize {
		self.waiting.len()
	}
}

impl RenderLoop {
	/// Answered after the next render, which draws one asked for the first time.
	pub(super) fn request_thumbnail(&mut self, thumbnail: Thumbnail, reply: Reply) {
		self.read_cache.lock().unwrap().touch_thumbnail(thumbnail.clone());
		let key = JpegKey::Thumbnail(thumbnail.clone());
		if let Some(entry) = self.read_cache.lock().unwrap().get(&key) {
			let _ = reply.send(Ok(CommandResult::Thumbnail(Some(entry.jpeg.clone()))));
			return;
		}
		self.thumbnails.waiting.entry(thumbnail).or_default().push(reply);
	}

	pub(super) fn answer_thumbnails(&mut self, event_sender: &mpsc::UnboundedSender<ProgramEvent>) {
		for (thumbnail, replies) in std::mem::take(&mut self.thumbnails.waiting) {
			if self.thumbnails.inflight.contains(&thumbnail) {
				self.thumbnails.waiting.entry(thumbnail).or_default().extend(replies);
				continue;
			}
			let revision = self.compositor.thumbnail_revision(&thumbnail).unwrap_or(0);
			let Some(texture) = self.compositor.thumbnail(&thumbnail).cloned() else {
				for reply in replies {
					let _ = reply.send(Ok(CommandResult::Thumbnail(None)));
				}
				continue;
			};
			let size = moq_video::Size::new(texture.width(), texture.height());
			let pending = match self.readback(&texture) {
				Ok(Some(pending)) => pending,
				Ok(None) => {
					// A shared Readback has a bounded in-flight depth. Keep these
					// requests alive for the next render instead of turning a busy
					// thumbnail into an HTTP error.
					self.thumbnails.waiting.entry(thumbnail).or_default().extend(replies);
					continue;
				}
				Err(error) => {
					let message = format!("{error:#}");
					for reply in replies {
						let _ = reply.send(Err(anyhow::anyhow!("{message}")));
					}
					continue;
				}
			};
			let events = event_sender.clone();
			self.thumbnails.inflight.insert(thumbnail.clone());
			tokio::spawn(async move {
				let result = tokio::task::spawn_blocking(move || encode_preview(size, pending))
					.await
					.map_err(anyhow::Error::from)
					.flatten();
				let _ = events.send(ProgramEvent::JpegReady {
					key: JpegKey::Thumbnail(thumbnail),
					revision,
					generation: 0,
					size,
					result,
					replies,
				});
			});
		}
	}
}
