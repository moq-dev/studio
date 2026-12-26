//! Each sound's and audio scene's level, taken once a step for every panel
//! that shows it.

use std::collections::BTreeMap;
use std::time::Duration;

use moq_audio::Level;
use moq_scene::Collection;
use moq_scene::source::Sources;

use super::{MUTE_DB, decibels};

/// How often levels are taken. Taking one resets it, so the panels read these
/// rather than each take their own and see half of it.
const STEP: Duration = Duration::from_millis(50);

/// Every playing sound's and audio scene's latest level.
#[derive(Default)]
pub(super) struct Levels {
	/// When the last step was taken, or `None` before the first.
	taken: Option<kio::clock::Instant>,
	/// By source name.
	sounds: BTreeMap<String, Level>,
	/// By audio scene name.
	mixes: BTreeMap<String, Level>,
}

impl Levels {
	/// Take the levels if a step is due: the loudest since the last taken.
	pub fn take(&mut self, sources: &Sources, collection: &Collection) {
		let now = kio::clock::now();
		let Some(taken) = self.taken else {
			self.taken = Some(now);
			return;
		};
		let elapsed = now.saturating_duration_since(taken);
		if elapsed < STEP {
			return;
		}
		// The rest of a step carries over, so steps keep their length whatever
		// the frame rate.
		let rest = elapsed.as_nanos() % STEP.as_nanos();
		self.taken = Some(now.saturating_sub(Duration::from_nanos(rest as u64)));

		let sounds = sources.iter();
		self.sounds = sounds
			.filter_map(|(name, feed)| Some((name.to_string(), feed.strip()?.level())))
			.collect();

		// As Listen plays it and viewers hear it, published sources included.
		let mixes = collection.audio_scenes.iter();
		self.mixes = mixes
			.filter_map(|scene| Some((scene.name.clone(), sources.listened(&scene.name)?.level())))
			.collect();
	}

	/// The source called `name`'s sound, after its gain and mute, or silence
	/// while it does not play.
	pub fn sound(&self, name: &str) -> Level {
		self.sounds.get(name).copied().unwrap_or_default()
	}

	/// The audio scene called `name`'s mix, or silence while it does not run.
	pub fn mix(&self, name: &str) -> Level {
		self.mixes.get(name).copied().unwrap_or_default()
	}
}

/// Where `amplitude` falls on a meter, from 0 at [`MUTE_DB`] to 1 at full scale.
pub(super) fn position(amplitude: f32) -> f32 {
	(1.0 - decibels(amplitude) / MUTE_DB).clamp(0.0, 1.0)
}

/// `level`'s RMS and peak where they fall on a meter, from 0 at [`MUTE_DB`]
/// to 1 at full scale, as [`kit::Meter::new`](crate::kit::Meter::new) takes
/// them.
pub(super) fn reading(level: Level) -> (f32, f32) {
	(position(level.rms()), position(level.peak()))
}
