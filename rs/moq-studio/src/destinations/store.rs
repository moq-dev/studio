//! The only persistent copy of destination credentials. No secret-bearing type
//! here is serializable to an API response or prints its contents via Debug.
use std::path::{Path, PathBuf};

use super::*;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
	kind: Protocol,
	settings: Saved,
	secret: String,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
	#[serde(default)]
	destinations: Vec<Entry>,
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
	kind: Option<Protocol>,
	name: Option<String>,
	url: Option<String>,
	stream_key: Option<String>,
	enabled: Option<bool>,
	audio: Option<AudioCodec>,
	encode: Option<Encode>,
}

impl std::fmt::Debug for Patch {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Patch").finish_non_exhaustive()
	}
}

#[derive(Debug)]
pub enum DestinationError {
	Missing,
	External,
}
impl std::fmt::Display for DestinationError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(match self {
			Self::Missing => "unknown destination",
			Self::External => "destinations file changed outside the mixer",
		})
	}
}
impl std::error::Error for DestinationError {}

#[derive(Debug)]
pub enum Change {
	Add(Patch),
	Update(String, Patch),
	Remove(String),
}

#[derive(Clone)]
pub struct Store {
	path: PathBuf,
	saved: Option<std::sync::Arc<str>>,
	file: File,
}

impl Store {
	pub fn load(path: PathBuf) -> anyhow::Result<Self> {
		let (file, saved): (File, _) = match std::fs::read_to_string(&path) {
			// A TOML diagnostic quotes the offending line, possibly a credential.
			Ok(text) => (
				toml::from_str(&text).map_err(|_| anyhow::anyhow!("invalid destinations file"))?,
				Some(text.into()),
			),
			Err(err) if err.kind() == std::io::ErrorKind::NotFound => (File::default(), None),
			Err(err) => return Err(err.into()),
		};
		file.validate()
			.map_err(|_| anyhow::anyhow!("invalid saved destination"))?;
		Ok(Self { path, file, saved })
	}

	pub fn settings(&self) -> impl Iterator<Item = &Saved> {
		self.file.destinations.iter().map(|entry| &entry.settings)
	}

	pub fn entries(&self) -> impl Iterator<Item = (&Saved, Endpoint)> {
		self.file.destinations.iter().map(|entry| {
			(
				&entry.settings,
				entry
					.settings
					.endpoint(&entry.secret)
					.expect("validated on load or mutation"),
			)
		})
	}

	pub fn changed(mut self, change: Change) -> anyhow::Result<Self> {
		self.file.apply(change)?;
		self.file.validate()?;
		let text = toml::to_string(&self.file).map_err(|_| anyhow::anyhow!("cannot serialize destinations"))?;
		if !crate::autosave::write_private(&self.path, &text, self.saved.as_deref().map(str::as_bytes))? {
			return Err(DestinationError::External.into());
		}
		self.saved = Some(text.into());
		Ok(self)
	}
}

impl File {
	fn validate(&self) -> anyhow::Result<()> {
		let settings: Vec<_> = self.destinations.iter().map(|entry| entry.settings.clone()).collect();
		validate(&settings)?;
		for entry in &self.destinations {
			let saved = &entry.settings;
			anyhow::ensure!(saved.protocol() == Some(entry.kind), "destination protocol mismatch");
			anyhow::ensure!(!saved.name.trim().is_empty(), "empty destination name");
			anyhow::ensure!(
				!saved.id.as_str().is_empty()
					&& saved
						.id
						.as_str()
						.bytes()
						.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
				"invalid destination id"
			);
			saved.endpoint(&entry.secret)?;
			if entry.kind == Protocol::Whip {
				let full: Url = entry.secret.parse()?;
				anyhow::ensure!(
					saved.url == full.origin().ascii_serialization().parse::<Url>()?,
					"WHIP host mismatch"
				);
			}
		}
		Ok(())
	}

	fn apply(&mut self, change: Change) -> anyhow::Result<()> {
		let find = |id: &str| {
			self.destinations
				.iter()
				.position(|entry| entry.settings.id.as_str() == id)
				.ok_or(DestinationError::Missing)
		};
		let (index, patch) = match change {
			Change::Add(patch) => (None, patch),
			Change::Update(id, patch) => (Some(find(&id)?), patch),
			Change::Remove(id) => {
				self.destinations.remove(find(&id)?);
				return Ok(());
			}
		};
		let old = index.map(|i| &self.destinations[i]);
		let saved = old.map(|entry| &entry.settings);
		let kind = patch
			.kind
			.or_else(|| old.map(|entry| entry.kind))
			.context("destination kind required")?;
		anyhow::ensure!(kind == Protocol::Rtmp || patch.stream_key.is_none(), "WHIP uses a URL");
		let address = patch
			.url
			.as_deref()
			.or_else(|| saved.map(|saved| saved.url.as_str()))
			.context("destination URL required")?;
		let typed =
			typed(kind, address, patch.stream_key.as_deref().unwrap_or_default(), saved).map_err(anyhow::Error::msg)?;
		let entry = Entry {
			kind,
			secret: typed
				.secret
				.or_else(|| old.map(|entry| entry.secret.clone()))
				.context("missing credential")?,
			settings: Saved {
				id: saved.map_or_else(Id::fresh, |saved| saved.id.clone()),
				name: patch
					.name
					.or_else(|| saved.map(|saved| saved.name.clone()))
					.unwrap_or_else(|| {
						name(
							kind,
							&self
								.destinations
								.iter()
								.map(|entry| entry.settings.clone())
								.collect::<Vec<_>>(),
						)
					}),
				url: typed.url,
				on: patch.enabled.or_else(|| saved.map(|saved| saved.on)).unwrap_or(true),
				audio: patch
					.audio
					.or_else(|| saved.map(|saved| saved.audio))
					.unwrap_or_default(),
				encode: patch
					.encode
					.or_else(|| saved.map(|saved| saved.encode))
					.unwrap_or_default(),
			},
		};
		match index {
			Some(i) => self.destinations[i] = entry,
			None => self.destinations.push(entry),
		}
		Ok(())
	}
}

pub fn default_path(scene: &Path) -> PathBuf {
	scene.with_extension("destinations.toml")
}

/// Refuse to keep credentials where the web server hands out every file.
#[cfg_attr(
	not(test),
	allow(dead_code, reason = "the compatibility wrapper is exercised by unit tests")
)]
pub fn check_private(path: &Path, web: Option<&Path>) -> anyhow::Result<()> {
	check_private_labeled(path, web, "--destinations")
}

/// Refuse a private path whose literal or resolved parent is served by the web router.
pub fn check_private_labeled(path: &Path, web: Option<&Path>, flag: &str) -> anyhow::Result<()> {
	let Some(web) = web else { return Ok(()) };
	let web = web.canonicalize().context("opening --web-dir")?;
	let literal_dir = match path.parent() {
		Some(dir) if !dir.as_os_str().is_empty() => dir,
		_ => Path::new("."),
	};
	let resolved = crate::autosave::resolve(path).context("resolving the destinations file")?;
	let absolute = |path: &Path| {
		let mut absolute = if path.is_absolute() {
			PathBuf::new()
		} else {
			std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
		};
		absolute.push(path);
		absolute
	};
	let lexical = |path: &Path| {
		let mut normalized = PathBuf::new();
		for component in path.components() {
			match component {
				std::path::Component::CurDir => {}
				std::path::Component::ParentDir => {
					normalized.pop();
				}
				std::path::Component::Normal(part) => normalized.push(part),
				std::path::Component::RootDir | std::path::Component::Prefix(_) => {
					normalized.push(component.as_os_str());
				}
			}
		}
		normalized
	};
	let canonicalize_missing = |path: &Path| {
		let mut current = path;
		let mut missing = Vec::new();
		loop {
			if let Ok(existing) = current.canonicalize() {
				let mut result = existing;
				for component in missing.iter().rev() {
					result.push(component);
				}
				break result;
			}
			let Some(name) = current.file_name() else {
				break path.to_path_buf();
			};
			missing.push(name.to_owned());
			current = current.parent().unwrap_or(Path::new("."));
		}
	};
	let absolute_path = absolute(path);
	let resolved_path = absolute(&resolved);
	for dir in [
		lexical(&absolute(literal_dir)),
		canonicalize_missing(&absolute(literal_dir)),
		lexical(&absolute_path),
		canonicalize_missing(&lexical(&absolute_path)),
		canonicalize_missing(&absolute_path),
		lexical(&resolved_path),
		canonicalize_missing(&resolved_path),
	] {
		anyhow::ensure!(!dir.starts_with(&web), "keep {flag} outside --web-dir");
	}
	Ok(())
}
