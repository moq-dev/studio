use super::*;
use hang::catalog::{AudioCodec, AudioConfig, VideoCodec, VideoConfig};
use moq_net::{Timestamp, frame::Frame, path::Relative, track};

#[tokio::test]
async fn only_a_changed_track_starts_a_new_baseline() {
	let _clock = kio::clock::Manual::new().install(&tokio::runtime::Handle::current());
	let origin = moq_tokio::origin::spawn();
	let route = origin.route("cam", Default::default()).unwrap();
	let video = route.broadcast().create_track("v", track::Info::default()).unwrap();
	let audio = route.broadcast().create_track("a", track::Info::default()).unwrap();
	route.announce().unwrap();
	let frame = |i| Frame::new(Timestamp::unscaled(i), b"frame".as_slice());
	let _video = video.append_group(frame(0)).unwrap();
	let _audio = audio.append_group(frame(0)).unwrap();

	let mut catalog = Catalog::default();
	let mut picture = VideoConfig::new("avc3.42c01f".parse::<VideoCodec>().unwrap());
	picture.broadcast = Some(Relative::new("cam").unwrap());
	let mut sound = AudioConfig::new(AudioCodec::Opus, 48_000, 2);
	sound.broadcast = picture.broadcast.clone();
	catalog.video.renditions.insert("v".into(), picture);
	catalog.audio.renditions.insert("a".into(), sound);

	let origin = origin.consume();
	// A blocked exporter has not subscribed to either track.
	let mut monitor = None;
	assert!(refresh(&mut monitor, media(&origin, catalog.clone()).await));
	assert_eq!(monitor.as_ref().unwrap().name(), "v");
	assert!(!moved(&mut monitor));
	let _next_video = video.append_group(frame(1)).unwrap();
	assert!(!refresh(&mut monitor, media(&origin, catalog.clone()).await));
	assert!(moved(&mut monitor), "a repeated listing lost video progress");

	catalog.video.renditions.get_mut("v").unwrap().enabled = false;
	assert!(refresh(&mut monitor, media(&origin, catalog).await));
	assert!(!moved(&mut monitor), "pre-existing audio counted as progress");
	let _next_audio = audio.append_group(frame(1)).unwrap();
	assert!(moved(&mut monitor), "the monitor did not follow audio");
}
