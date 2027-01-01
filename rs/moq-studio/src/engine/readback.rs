//! JPEG preview and thumbnail readback cache.

use super::*;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum JpegKey {
	Preview(PreviewStage),
	Thumbnail(Thumbnail),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum PreviewStage {
	Program,
	OffAir,
}

pub(super) struct JpegEntry {
	pub(super) revision: u64,
	pub(super) size: moq_video::Size,
	pub(super) jpeg: bytes::Bytes,
}

#[derive(Default)]
pub(super) struct ReadCache {
	entries: HashMap<JpegKey, JpegEntry>,
	revisions: HashMap<JpegKey, u64>,
	pub(crate) asked: BTreeMap<Thumbnail, Instant>,
}

impl ReadCache {
	pub(super) fn get(&self, key: &JpegKey) -> Option<JpegEntry> {
		let entry = self.entries.get(key)?;
		(self.revisions.get(key) == Some(&entry.revision)).then(|| JpegEntry {
			revision: entry.revision,
			size: entry.size,
			jpeg: entry.jpeg.clone(),
		})
	}

	#[cfg(test)]
	pub(super) fn thumbnail(&mut self, thumbnail: &Thumbnail) -> Option<bytes::Bytes> {
		let jpeg = self.get(&JpegKey::Thumbnail(thumbnail.clone()))?.jpeg;
		self.asked.insert(thumbnail.clone(), kio::clock::now());
		Some(jpeg)
	}

	pub(super) fn touch_thumbnail(&mut self, thumbnail: Thumbnail) {
		self.asked.insert(thumbnail, kio::clock::now());
	}

	pub(super) fn set_revision(&mut self, key: JpegKey, revision: Option<u64>) {
		match revision {
			Some(revision) => {
				if self.revisions.insert(key.clone(), revision) != Some(revision) {
					self.entries.remove(&key);
				}
			}
			None => {
				self.revisions.remove(&key);
				self.entries.remove(&key);
			}
		}
	}

	pub(super) fn insert(&mut self, key: JpegKey, entry: JpegEntry) {
		if self.revisions.get(&key) == Some(&entry.revision) {
			self.entries.insert(key, entry);
		}
	}

	pub(super) fn shown(&mut self, now: Instant) -> Vec<Thumbnail> {
		let mut expired = Vec::new();
		self.asked.retain(|thumbnail, asked| {
			let shown = now.saturating_duration_since(*asked) < thumbnails::LINGER;
			if !shown {
				expired.push(thumbnail.clone());
			}
			shown
		});
		for thumbnail in expired {
			let key = JpegKey::Thumbnail(thumbnail);
			self.entries.remove(&key);
			self.revisions.remove(&key);
		}
		self.asked.keys().cloned().collect()
	}
}
