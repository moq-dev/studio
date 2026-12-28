//! Small pictures of single scenes and sources for the producer page. One is
//! drawn only while someone keeps asking for it, so an unwatched one costs
//! nothing and an unplaced guest is decoded only while a producer looks at them.

use super::*;

/// How long one stays drawn after the last request: past a client asking once a second.
const LINGER: Duration = Duration::from_secs(2);
/// Sharp enough for a card on a high density display, at a rate that reads as live.
const DETAIL: Detail = Detail { side: 384, rate: 5 };

type Reply = oneshot::Sender<anyhow::Result<CommandResult>>;

/// Keyed by what each shows, so requests for the same one share a picture.
#[derive(Default)]
pub(super) struct Thumbnails {
	asked: BTreeMap<Thumbnail, Instant>,
	waiting: BTreeMap<Thumbnail, Vec<Reply>>,
}

impl Thumbnails {
	/// What to draw at `now`.
	pub fn shown(&mut self, now: Instant) -> Vec<(Thumbnail, Detail)> {
		self.asked
			.retain(|_, asked| now.saturating_duration_since(*asked) < LINGER);
		self.asked.keys().map(|thumbnail| (thumbnail.clone(), DETAIL)).collect()
	}

	/// Tell everyone waiting that nothing could be drawn.
	pub fn fail(&mut self, error: &moq_scene::Error) {
		for reply in std::mem::take(&mut self.waiting).into_values().flatten() {
			let _ = reply.send(Err(anyhow::anyhow!("cannot draw a thumbnail: {error}")));
		}
	}
}

impl Program {
	/// Answered after the next render, which draws one asked for the first time.
	pub(super) fn request_thumbnail(&mut self, thumbnail: Thumbnail, reply: Reply) {
		self.thumbnails.asked.insert(thumbnail.clone(), kio::clock::now());
		self.thumbnails.waiting.entry(thumbnail).or_default().push(reply);
	}

	pub(super) fn answer_thumbnails(&mut self) {
		for (thumbnail, replies) in std::mem::take(&mut self.thumbnails.waiting) {
			let copy = self
				.compositor
				.thumbnail(&thumbnail)
				.map(|texture| {
					let size = moq_video::Size::new(texture.width(), texture.height());
					let mut readback =
						moq_video::render::readback::Readback::new(&self.gpu.device, &self.gpu.queue, size)?;
					let pending = readback.copy(texture)?.context("no thumbnail readback buffer")?;
					anyhow::Ok((size, pending))
				})
				.transpose();
			tokio::spawn(async move {
				let jpeg = match copy {
					Ok(Some((size, pending))) => tokio::task::spawn_blocking(move || encode_preview(size, pending))
						.await
						.map_err(anyhow::Error::from)
						.flatten()
						.map(Some),
					Ok(None) => Ok(None),
					Err(error) => Err(error),
				};
				for reply in replies {
					let _ = reply.send(match &jpeg {
						Ok(jpeg) => Ok(CommandResult::Thumbnail(jpeg.clone())),
						Err(error) => Err(anyhow::anyhow!("{error:#}")),
					});
				}
			});
		}
	}
}
