//! A clip's first sound is heard as it begins, and with its first picture,
//! whichever thread the host stops running meanwhile.

use super::*;

impl Ear {
	/// Move the clock to `until` with the audio thread not running, then mix
	/// what it missed in one go, hearing silence where the bus skipped.
	async fn stall(&mut self, until: Instant) {
		until_time(until).await;
		self.catch_up(until);
	}

	fn catch_up(&mut self, until: Instant) {
		self.at = until;
		let rate = moq_audio::bus::Config::default().sample_rate;
		self.mixer.advance_to(until - self.origin, rate);
		while let std::task::Poll::Ready(Some(block)) = self.reader.poll_read(&kio::Waiter::noop()) {
			let channels = block.data.len() / block.frames();
			self.heard.resize(block.position as usize, 0.0);
			self.heard.extend(block.data.iter().step_by(channels));
		}
		self.heard.resize(Self::frames(until - self.origin), 0.0);
	}
}

/// How far apart `feed`'s play began and `ear` first heard it.
fn apart(ear: &Ear, feed: &Feed) -> Duration {
	let begun = feed.run().begun.expect("it began");
	let onset = ear.onset().expect("it sounds");
	onset
		.saturating_duration_since(begun)
		.max(begun.saturating_duration_since(onset))
}

/// Play the tone on a bus that mixes only as `play` mixes it.
async fn tone(play: impl AsyncFnOnce(&mut Ear, &Sources, Vec<Driver>)) {
	local(async {
		let dir = tempfile::tempdir().unwrap();
		let (mut context, _origin) = context(dir.path());
		let (bus, driver) = Bus::new(Default::default()).unwrap();
		let (mixer, mixed) = Mixer::new(driver, kio::clock::now());
		context.bus = bus;
		context.mixed = mixed;
		let mut sources = Sources::new(context);
		let collection = media(dir.path(), &[("tone.webm", TONE, false, false)]);
		let drivers = sources.sync(&collection);
		let program = sources.mix(crate::AudioScene::DEFAULT).unwrap().clone();
		let mut ear = Ear::new(mixer, &sources, &program);
		ear.step().await;
		play(&mut ear, &sources, drivers).await;
	})
	.await;
}

/// The audio thread stalls just as a clip begins, for longer than the bus holds
/// and any encoder reads back, as in moq-dev/studio#492. The sound handed over
/// before it still plays at its moment.
#[tokio::test(start_paused = true)]
async fn a_stalled_audio_clock_keeps_a_clips_first_sound() {
	for stall in [150, 240, 291, 2_000] {
		tone(async |ear, sources, drivers| {
			start(sources, drivers).await;
			let feed = sources.get("tone.webm").unwrap();
			let begun = until(|| feed.run().begun).await;
			// What was handed over in time, before the stall runs it late.
			let settled = kio::clock::now().saturating_add(Duration::from_millis(1));
			until_time(settled).await;
			ear.stall(begun.saturating_add(Duration::from_millis(stall))).await;
			let apart = apart(ear, feed);
			assert!(apart < BLOCK, "{apart:?} apart after a {stall} ms stall");
		})
		.await;
	}
}

/// A clip decoded while the audio thread is stalled begins once the bus can
/// sound it, rather than at a moment the bus then skips.
#[tokio::test(start_paused = true)]
async fn a_clip_begins_once_a_stalled_audio_clock_resumes() {
	for stall in [120, 240, 2_000] {
		tone(async |ear, sources, drivers| {
			until_time(ear.at.saturating_add(Duration::from_millis(stall))).await;
			start(sources, drivers).await;
			let feed = sources.get("tone.webm").unwrap();
			// It decodes well within the 150 ms the stall goes on for.
			let resumed = kio::clock::now().saturating_add(Duration::from_millis(150));
			ear.stall(resumed).await;
			let begun = until(|| feed.run().begun).await;
			while ear.at < begun.saturating_add(Duration::from_millis(100)) {
				ear.step().await;
			}
			let apart = apart(ear, feed);
			assert!(apart < BLOCK, "{apart:?} apart after a {stall} ms stall");
		})
		.await;
	}
}

/// Once a clip begins, its driver may stall for longer than the lead its first
/// sound had without the bus running dry.
#[tokio::test(start_paused = true)]
async fn a_stalled_driver_keeps_a_clip_sounding() {
	tone(async |ear, sources, drivers| {
		start(sources, drivers).await;
		let feed = sources.get("tone.webm").unwrap();
		let begun = until(|| feed.run().begun).await;
		let settled = kio::clock::now().saturating_add(Duration::from_millis(1));
		until_time(settled).await;
		// Nothing here awaits, so the driver never runs.
		let stalled = begun.saturating_add(Duration::from_millis(100));
		ear.catch_up(stalled);
		let apart = apart(ear, feed);
		assert!(apart < BLOCK, "{apart:?} apart");
		let tail = ear.peak(
			stalled.saturating_sub(Duration::from_millis(20)),
			Duration::from_millis(20),
		);
		assert!(tail > 0.05, "it sounds on: {tail}");
	})
	.await;
}
