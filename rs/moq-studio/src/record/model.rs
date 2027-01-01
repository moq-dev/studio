//! Each replacement detaches audio and drains the old video, then a new
//! subscription takes the current catalog, exactly as the next file does.
use super::*;
use futures_util::FutureExt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Update {
	Audio,
	Half,
	Wide,
	Tall,
	Tie,
	Preferred,
	Close,
}

impl Update {
	fn publish(self, catalog: &mut moq_mux::catalog::Producer) -> Option<&'static str> {
		let mut media = hang::Catalog::default();
		media.audio.renditions.insert(
			"audio".into(),
			hang::catalog::AudioConfig::new(hang::catalog::AudioCodec::Opus, 48000, 2),
		);
		let mut add = |name: &str, width, height, preference| {
			let mut video =
				hang::catalog::VideoConfig::new("avc3.42c01f".parse::<hang::catalog::VideoCodec>().unwrap());
			video.coded_width = Some(width);
			video.coded_height = Some(height);
			video.preference = preference;
			video.enabled = false;
			media.video.renditions.insert(name.into(), video);
		};
		if self != Self::Audio {
			add("half", 960, 540, 3);
		}
		if matches!(self, Self::Wide | Self::Tall | Self::Tie | Self::Preferred) {
			add("canvas-a", 1920, 1080, 0);
		}
		match self {
			Self::Tall => add("canvas-b", 1440, 1920, 0),
			Self::Tie => add("canvas-b", 1080, 1920, 0),
			Self::Preferred => add("canvas-b", 640, 360, 1),
			_ => {}
		}
		catalog.mutate(|c| *c = media, None).unwrap();
		match self {
			Self::Wide => Some("canvas-a"),
			Self::Tall | Self::Tie | Self::Preferred => Some("canvas-b"),
			_ => None,
		}
	}
}

fn listing(source: &moq_net::broadcast::Producer, close: &watch::Sender<bool>) -> Listing {
	Listing {
		catalog: moq_mux::catalog::Consumer::new(&source.consume(), CatalogFormat::Hang)
			.now_or_never()
			.unwrap()
			.unwrap(),
		last: None,
		replaced: watch::Sender::new(false),
		closing: close.subscribe(),
		stop: watch::channel(false).1,
		video: true,
	}
}

fn selected(list: &mut Listing) -> Poll<Option<String>> {
	list.poll_next(&kio::Waiter::noop()).map(|result| {
		result.unwrap().map(|timed| {
			let tracks = timed.value.video.renditions;
			assert_eq!(tracks.len(), 1);
			let (name, config) = tracks.into_iter().next().unwrap();
			assert!(config.enabled);
			assert_eq!(timed.value.audio.renditions.is_empty(), *list.replaced.borrow());
			name
		})
	})
}

struct Files;
impl klaw::History for Files {
	type Event = Update;
	type Observation = ();
	fn events(&self, history: &[Update], _: &(), out: &mut Vec<Update>) {
		use Update::*;
		if history.last() != Some(&Close) {
			out.extend(
				[Audio, Half, Wide, Tall, Tie, Preferred, Close]
					.into_iter()
					.filter(|e| Some(e) != history.last()),
			);
		}
	}
	fn quiet(&self, _: &()) -> Result<(), &'static str> {
		Ok(())
	}
	fn replay(&self, history: &[Update], cx: &mut klaw::ReplayCx) -> Result<(), klaw::Disabled> {
		let mut source = moq_net::broadcast::Info::new().produce();
		let mut catalog = moq_mux::catalog::Producer::new(&mut source, Default::default()).unwrap();
		let close = watch::Sender::new(false);
		let mut list = listing(&source, &close);
		let mut previous = None;
		for update in history {
			if *update == Update::Close {
				close.send_replace(true);
				// Closing drains outstanding tracks through catalog EOF. Publish a
				// distinct non-canvas update (identical snapshots are coalesced).
				if catalog.snapshot().video.renditions.is_empty() {
					Update::Half
				} else {
					Update::Audio
				}
				.publish(&mut catalog);
				if previous.is_some() {
					cx.require(selected(&mut list).is_pending(), "keep remaining audio until EOF");
					catalog.finish().unwrap();
				}
				cx.require(selected(&mut list) == Poll::Ready(None), "no new file during close");
				break;
			}
			let next = update.publish(&mut catalog);
			if let Some(old) = previous
				&& next != previous
			{
				cx.require(
					selected(&mut list) == Poll::Ready(Some(String::from(old))),
					"old file drains only old video",
				);
				cx.require(
					*list.replaced.borrow() && selected(&mut list) == Poll::Ready(None),
					"roll exactly once",
				);
				list = listing(&source, &close);
			}
			let expected = next.map_or(Poll::Pending, |name| Poll::Ready(Some(name.to_owned())));
			cx.require(selected(&mut list) == expected, "file waits for best canvas");
			cx.require(!*list.replaced.borrow(), "stable selection");
			previous = next;
		}
		Ok(())
	}
}

#[tokio::test(start_paused = true)]
async fn canvas_histories() {
	// Every pair of snapshots, including resize and close. The async test chains two rollovers.
	klaw::history(Files).up_to(2).audit().check().unwrap();
}

#[tokio::test(start_paused = true)]
async fn video_rollover_and_close_while_waiting() {
	let mut source = moq_net::broadcast::Info::new().produce();
	let mut catalog = moq_mux::catalog::Producer::new(&mut source, Default::default()).unwrap();
	let close = watch::Sender::new(false);
	let mut list = listing(&source, &close);
	for (first, next) in [(Update::Wide, "canvas-a"), (Update::Tall, "canvas-b")] {
		Update::Half.publish(&mut catalog);
		assert!(list.next().now_or_never().is_none());
		first.publish(&mut catalog);
		let header = list.next().await.unwrap().unwrap().value;
		assert!(header.video.renditions.contains_key(next));
		Update::Audio.publish(&mut catalog);
		let tail = list.next().await.unwrap().unwrap().value;
		assert!(tail.video.renditions.contains_key(next));
		assert!(tail.audio.renditions.is_empty());
		assert!(*list.replaced.borrow());
		assert!(list.next().await.unwrap().is_none());
		list = listing(&source, &close);
	}
	assert!(list.next().now_or_never().is_none());
	close.send_replace(true);
	catalog.finish().unwrap();
	assert!(list.next().await.unwrap().is_none());
}

// Close on an audio-only program while a video recording is still waiting
// for its first canvas. No audio-only init segment should reach disk.
#[tokio::test(start_paused = true)]
async fn close_video_recording_before_first_canvas() {
	let dir = tempfile::tempdir().unwrap();
	let origin = moq_tokio::origin::spawn();
	let route = origin.route("studio", moq_net::origin::RouteOptions::hidden()).unwrap();
	let mut source = route.broadcast().clone();
	let mut catalog = moq_mux::catalog::Producer::new(&mut source, Default::default()).unwrap();
	Update::Audio.publish(&mut catalog);
	route.announce().unwrap();
	let program = moq_mux::Source::new(origin.consume(), source.consume());
	let recorder = Recorder::new(Inputs { program, video: true }, dir.path(), Path::new("show.toml")).unwrap();
	let mut demand = source.demand();
	assert!(!demand.wanted());
	recorder.start().unwrap();
	// Wait until the exporter subscribes to the audio-only catalog.
	while !demand.wanted() {
		demand.wanted_changed().await.unwrap();
	}
	assert!(recorder.active());
	recorder.close();
	catalog.finish().unwrap();
	recorder.done().await;
	let status = recorder.status().unwrap();
	assert_eq!(status.files.len(), 1);
	assert_eq!(status.files[0].finished, Some(Finished::Empty));
	assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
