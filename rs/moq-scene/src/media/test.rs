use super::tests::SILENT;
use super::*;

/// Extend the silent fixture with copies of its independently decodable
/// half-second cluster. Keep its SimpleBlocks unchanged, replace the CRC
/// and timestamp with a fresh timestamp and make the Segment open-ended.
pub(crate) fn silent(seconds: u16) -> Vec<u8> {
	clusters((0..u32::from(seconds) * 2).map(|n| n * 500), |blocks| blocks.to_vec())
}

/// A file of the silent fixture's first picture alone, `pictures` times over at
/// the same moment.
pub(crate) fn moment(pictures: usize) -> Vec<u8> {
	clusters([0], |blocks| {
		let length = usize::from(u16::from_be_bytes(blocks[1..3].try_into().unwrap()) & 0x3fff);
		assert_eq!(blocks[1] & 0xc0, 0x40, "a two-byte block length");
		blocks[..3 + length].repeat(pictures)
	})
}

fn clusters(times: impl IntoIterator<Item = u32>, edit: impl Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
	let cluster = SILENT
		.windows(4)
		.position(|tag| tag == [0x1f, 0x43, 0xb6, 0x75])
		.unwrap();
	let mut file = SILENT[..cluster].to_vec();
	let segment = file.windows(4).position(|tag| tag == [0x18, 0x53, 0x80, 0x67]).unwrap();
	file[segment + 4..segment + 12].copy_from_slice(&0x01ff_ffff_ffff_ffff_u64.to_be_bytes());
	let length = u16::from_be_bytes(SILENT[cluster + 4..cluster + 6].try_into().unwrap()) & 0x3fff;
	let blocks = &SILENT[cluster + 6 + 9..cluster + 6 + length as usize];
	assert_eq!(blocks[0], 0xa3);
	let blocks = edit(blocks);
	for time in times {
		file.extend_from_slice(&SILENT[cluster..cluster + 4]);
		file.extend_from_slice(&(0x4000 | (blocks.len() as u16 + 6)).to_be_bytes());
		file.extend_from_slice(&[0xe7, 0x84]);
		file.extend_from_slice(&time.to_be_bytes());
		file.extend_from_slice(&blocks);
	}
	file
}

/// Each half exceeds moq-net's history of 1024 group verdicts (two
/// groups a second). Once that fills, doubling the file must not grow
/// the peak beyond the cost of one more batch at a sweep boundary.
#[tokio::test(start_paused = true)]
async fn a_long_file_reclaims_old_packets() {
	let bytes = silent(1200);
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("long.mkv");
	std::fs::write(&path, &bytes).unwrap();
	let clip = Clip::open(&path).unwrap();
	let (mut stream, read) = (clip.stream, clip.video_read);
	assert!(!stream.finished());
	assert!(stream.latest <= AHEAD);
	let pool = stream.broadcast.info().pool.clone();
	let mut peak = [0; 2];
	let mut batch = 0;
	let start = kio::clock::now();
	while !stream.finished() {
		kio::clock::sleep_until(start.saturating_add(stream.latest.saturating_sub(AHEAD))).await;
		read.reached(stream.latest.saturating_sub(AHEAD));
		stream.reclaim(None);
		let before = pool.charged();
		stream = stream.advance().unwrap();
		batch = batch.max(pool.charged() - before);
		let half = usize::from(stream.latest >= Duration::from_secs(600));
		peak[half] = peak[half].max(pool.used());
	}
	assert_eq!(stream.latest, Duration::from_millis(1_199_900));
	assert!(pool.charged() > bytes.len() as u64);
	assert!(peak[0] < bytes.len() as u64 / 2);
	assert!(peak[1] <= peak[0] + batch, "peaks {peak:?}, batch {batch}");
	drop(stream);
	// The test's pool handle alone keeps the catalog's spare DEFLATE
	// encoder (moq-net model/flate.rs, ENCODER_HEAP). No cached packets.
	assert_eq!(pool.used(), 12 * (1 << 15));
}

/// Probing a video decoder can outlast the default freshness budget.
/// The sound must still start from the beginning once pictures are ready.
#[tokio::test(start_paused = true)]
async fn a_slow_decoder_open_keeps_the_first_sound() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("clip.mkv");
	std::fs::write(&path, tests::CLIP).unwrap();
	let mut clip = Clip::open(&path).unwrap();
	while !clip.stream.finished() {
		clip.stream = clip.stream.advance().unwrap();
	}
	let broadcast = clip.consume();
	let (name, config) = clip.audio.as_ref().unwrap();
	let mut options = moq_audio::decode::Options::new();
	options.delay.max = None;
	let mut consumer = moq_audio::decode::Consumer::new(&broadcast, config, name.clone(), options)
		.await
		.unwrap();
	kio::clock::sleep_until(kio::clock::now().saturating_add(hang::container::MAX_AGE * 2)).await;
	let mut frames = Vec::new();
	while let Some(next) = consumer.read().await.unwrap() {
		if let moq_audio::decode::Read::Frame(frame) = next {
			frames.push(Duration::try_from(frame.timestamp).unwrap());
		}
	}
	assert_eq!(frames.first(), Some(&Duration::ZERO));
	assert_eq!(frames.len(), 51);
}

/// Opening an MP4 can choose its tracks from the index alone. Damage its
/// payload after opening and verify the first read actually goes to disk.
#[tokio::test(start_paused = true)]
async fn mp4_payload_is_read_on_demand() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("clip.mp4");
	std::fs::write(&path, tests::REGULAR).unwrap();
	let clip = Clip::open(&path).unwrap();
	assert!(clip.audio.is_some() && clip.video.is_some());
	assert!(!clip.stream.finished());
	std::fs::OpenOptions::new()
		.write(true)
		.open(path)
		.unwrap()
		.set_len(0)
		.unwrap();
	assert!(clip.stream.advance().is_err());
}

/// The PMT announces both streams but the first video SPS arrives two
/// seconds after the sound. Remove just the video packets up to the second
/// keyframe in the upstream TS fixture (PID and byte position from ffprobe).
#[tokio::test(start_paused = true)]
async fn a_late_ts_video_is_selected_with_its_audio() {
	let ts = include_bytes!("../../../../moq/rs/moq-mux/src/container/ts/test_data/bbb5s_cbr.ts");
	let mut bytes = Vec::new();
	for (i, packet) in ts.as_chunks::<188>().0.iter().enumerate() {
		let pid = u16::from_be_bytes([packet[1], packet[2]]) & 0x1fff;
		if pid != 0x100 || i * 188 >= 100_204 {
			bytes.extend_from_slice(packet);
		}
	}
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("late.ts");
	std::fs::write(&path, bytes).unwrap();
	let clip = Clip::open(&path).unwrap();
	assert!(clip.audio.is_some() && clip.video.is_some());
	assert!(!clip.stream.finished());
}

/// 100 Mbit/s of input must fit under the time limit. Faster sources
/// reach byte pressure sooner, without failing the playback.
#[test]
fn a_fast_reader_waits_for_playback_by_time_and_bytes() {
	let mut pace = Window::default();
	let mut through = Duration::ZERO;
	for second in 1..=60 {
		let latest = Duration::from_secs(second);
		let (due, _) = pace.through(latest, 100_000_000 / 8 * second, CACHE);
		assert!(due >= through && due >= latest.saturating_sub(AHEAD));
		through = due;
	}
	let mut pace = Window::default();
	let half = u64::from(SAMPLE) / 2;
	assert_eq!(
		pace.through(Duration::from_millis(200), half, CACHE),
		(Duration::ZERO, true)
	);
	assert_eq!(
		pace.through(Duration::from_millis(400), 2 * half, CACHE),
		(Duration::from_millis(200), true)
	);
	assert_eq!(
		pace.through(Duration::from_millis(600), 3 * half, CACHE),
		(Duration::from_millis(400), true)
	);
}

/// Remove both audio fragments while leaving their track declared in moov.
/// No decoder should wait for an audio sample that can never arrive.
#[tokio::test(start_paused = true)]
async fn an_empty_mp4_track_does_not_hold_up_the_picture() {
	let mut mp4 = tests::FRAGMENTED.to_vec();
	let trafs: Vec<_> = mp4
		.windows(4)
		.enumerate()
		.filter_map(|(i, tag)| (tag == b"traf").then_some(i))
		.collect();
	assert_eq!(trafs.len(), 4);
	for &at in trafs.iter().skip(1).step_by(2) {
		mp4[at..at + 4].copy_from_slice(b"free");
	}
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("empty.mp4");
	std::fs::write(&path, mp4).unwrap();
	let clip = Clip::open(&path).unwrap();
	assert!(clip.video.is_some() && clip.audio.is_none());
}

/// Until both decoders have their first frame, reading past the normal
/// window cannot wait for a playback clock that has yet to start.
#[tokio::test(start_paused = true)]
async fn startup_reads_through_a_late_track_without_waiting_for_playback() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("late.mkv");
	std::fs::write(&path, silent(10)).unwrap();
	let clip = Clip::open(&path).unwrap();
	let (name, config) = clip.video.as_ref().unwrap();
	let subscription = moq_net::track::Subscription::default().with_ranges([moq_net::track::Start::Oldest.into()]);
	let mut track = clip
		.consume()
		.track(Reference::track(config, name))
		.unwrap()
		.subscribe(subscription)
		.await
		.unwrap()
		.ordered();
	let before = kio::clock::now();
	// Simulate a decoder that only produces its first output at EOF.
	let read = async {
		let mut count = 0;
		while let Some(mut group) = track.next_group().await? {
			while group.read_frame().await?.is_some() {
				count += 1;
			}
		}
		Ok::<_, Error>(count)
	};
	let (stream, count) = clip.stream.prime(read).await.unwrap();
	assert_eq!(count, 100);
	assert_eq!(stream.latest, Duration::from_millis(9900));
	assert_eq!(kio::clock::now(), before);
}

/// Scale the cache down to the cost of about four seconds of this file
/// to exercise byte pressure without a huge fixture.
/// Read the real packet payloads on the playback clock across evictions.
#[tokio::test(start_paused = true)]
async fn cache_pressure_keeps_every_unplayed_frame() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("pressure.mkv");
	std::fs::write(&path, silent(20)).unwrap();
	let clip = Clip::open(&path).unwrap();
	let (name, config) = clip.video.as_ref().unwrap();
	let subscription = moq_net::track::Subscription::default().with_ranges([moq_net::track::Start::Oldest.into()]);
	let mut track = clip
		.consume()
		.track(Reference::track(config, name))
		.unwrap()
		.subscribe(subscription)
		.await
		.unwrap()
		.ordered();
	let pool = clip.stream.broadcast.info().pool.clone();
	let before = pool.charged();
	let stream = clip.stream.advance().unwrap();
	// Even the fixed catalog allocation exceeds this target, so
	// every rotation applies pressure to all unprotected groups.
	let budget = 4 * (pool.charged() - before);
	assert!(pool.used() > budget);
	let start = kio::clock::now();
	let read = async {
		let mut count = 0;
		while let Some(mut group) = track.next_group().await.unwrap() {
			while let Some(frame) = group.read_frame().await.unwrap() {
				let at = Duration::from_millis(count * 100);
				assert_eq!(Duration::try_from(frame.timestamp).unwrap(), at);
				kio::clock::sleep_until(start.saturating_add(at)).await;
				count += 1;
			}
		}
		assert_eq!(count, 200);
	};
	let (done, ()) = tokio::join!(stream.read_ahead(start, Duration::ZERO, budget), read);
	assert!(done.unwrap().finished());
	assert!(pool.charged() - before > budget);
}

/// A slow first decode, even on a warm file, reads only as far as the
/// first access unit. Reproduce a decoder asking for reordered frames
/// one at a time before it produces its first picture.
#[tokio::test(start_paused = true)]
async fn startup_reads_only_the_packets_requested_by_the_codec() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("warm.mkv");
	std::fs::write(&path, silent(60)).unwrap();
	let clip = Clip::open(&path).unwrap();
	let (name, config) = clip.video.as_ref().unwrap();
	let subscription = moq_net::track::Subscription::default().with_ranges([moq_net::track::Start::Oldest.into()]);
	let subscriber = clip
		.consume()
		.track(Reference::track(config, name))
		.unwrap()
		.subscribe(subscription)
		.await
		.unwrap();
	let mut packets = moq_mux::container::Consumer::new(subscriber, Wire::try_from(config).unwrap());
	let mut stream = clip.stream;
	let pool = stream.broadcast.info().pool.clone();
	for i in 0..32 {
		let (next, packet) = stream.prime(packets.read()).await.unwrap();
		stream = next;
		let Some(moq_mux::container::Read::Frame { frame, .. }) = packet else {
			panic!("missing packet {i}")
		};
		let at = Duration::from_millis(i * 100);
		assert_eq!(Duration::try_from(frame.timestamp).unwrap(), at);
		let before = pool.charged();
		kio::clock::sleep_until(kio::clock::now().saturating_add(hang::container::MAX_AGE * 2)).await;
		assert_eq!(pool.charged(), before);
		assert!(stream.latest <= at + AHEAD);
	}
	assert!(!stream.finished());
}

/// Finish the audio track while the video still has unplayed groups.
/// A finished output keeps its producer handle until both decoders drain.
#[tokio::test(start_paused = true)]
async fn a_finished_mp4_track_stays_pinnable_during_the_longer_track() {
	let mut mp4 = tests::FRAGMENTED.to_vec();
	let last = mp4.windows(4).rposition(|tag| tag == b"traf").unwrap();
	mp4[last..last + 4].copy_from_slice(b"free");
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("short-audio.mp4");
	std::fs::write(&path, mp4).unwrap();
	let mut stream = Clip::open(&path).unwrap().stream.advance().unwrap();
	let Import::Indexed { outputs, done, .. } = &stream.import else {
		unreachable!()
	};
	assert_eq!(outputs.len(), 1);
	assert!(matches!(done.as_slice(), [Done::Audio(_)]));
	assert_eq!(stream.keep.len(), 2);
	assert!(stream.keep.iter().all(|(track, _)| track.pin(..).is_some()));
	stream.reclaim(Some(0));
	assert_eq!(stream.broadcast.info().pool.capacity(), None);
}

/// The clip's pictures and sound over and over for `seconds`, each `span`
/// seconds of pictures written before the sound that plays with them.
fn uneven(seconds: u32, span: u32) -> Vec<u8> {
	// Each block of the clip's clusters: its track, time, flags, and payload.
	let mut blocks = Vec::new();
	let size = |at: &mut usize| {
		let first = tests::CLIP[*at];
		let length = first.leading_zeros() as usize + 1;
		let mut value = u64::from(first) & ((1 << (8 - length)) - 1);
		for byte in &tests::CLIP[*at + 1..*at + length] {
			value = value << 8 | u64::from(*byte);
		}
		*at += length;
		value as usize
	};
	let cluster = |at: usize| tests::CLIP[at..].starts_with(&[0x1f, 0x43, 0xb6, 0x75]);
	let start = (0..tests::CLIP.len()).find(|at| cluster(*at)).unwrap();
	let mut at = start;
	while cluster(at) {
		at += 4;
		let length = size(&mut at);
		let end = at + length;
		let mut base = 0;
		while at < end {
			let id = tests::CLIP[at];
			at += 1;
			let length = size(&mut at);
			let body = &tests::CLIP[at..at + length];
			match id {
				0xe7 => base = body.iter().fold(0, |value, byte| value << 8 | u32::from(*byte)),
				0xa3 => blocks.push((
					body[0] & 0x7f,
					base.saturating_add_signed(i16::from_be_bytes([body[1], body[2]]).into()),
					body[3],
					&body[4..],
				)),
				_ => {}
			}
			at += length;
		}
	}
	let (video, audio): (Vec<_>, Vec<_>) = blocks.into_iter().partition(|(track, ..)| *track == 1);
	assert!(
		video.len() == 10 && audio.len() >= 50,
		"{} and {}",
		video.len(),
		audio.len()
	);

	let mut file = tests::CLIP[..start].to_vec();
	let segment = file.windows(4).position(|tag| tag == [0x18, 0x53, 0x80, 0x67]).unwrap();
	file[segment + 4..segment + 12].copy_from_slice(&0x01ff_ffff_ffff_ffff_u64.to_be_bytes());
	for from in (0..seconds).step_by(span as usize) {
		for track in [&video, &audio] {
			for second in from..from + span {
				// A cluster per block, so each has its own time.
				for (track, time, flags, payload) in track.iter().filter(|(_, time, ..)| *time < 1_000) {
					let wide = |length: usize| (0x1000_0000 | length as u32).to_be_bytes();
					file.extend_from_slice(&[0x1f, 0x43, 0xb6, 0x75]);
					file.extend_from_slice(&wide(6 + 5 + 4 + payload.len()));
					file.extend_from_slice(&[0xe7, 0x84]);
					file.extend_from_slice(&(second * 1_000 + time).to_be_bytes());
					file.push(0xa3);
					file.extend_from_slice(&wide(4 + payload.len()));
					file.extend_from_slice(&[0x80 | track, 0, 0, *flags]);
					file.extend_from_slice(payload);
				}
			}
		}
	}
	file
}

/// However unevenly a file interleaves its tracks, and however far one decoder
/// falls behind the clock, neither loses a packet it has yet to read, while
/// what both have read goes.
#[tokio::test(start_paused = true)]
async fn an_uneven_file_keeps_what_a_late_reader_has_yet_to_read() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("uneven.mkv");
	std::fs::write(&path, uneven(60, 4)).unwrap();
	let clip = Clip::open(&path).unwrap();
	let broadcast = clip.consume();
	let pool = clip.stream.broadcast.info().pool.clone();
	let before = pool.used();
	let start = kio::clock::now();
	let read = async |name: String, wire: Wire, progress: Progress, stall: bool| {
		let subscription = moq_net::track::Subscription::default().with_ranges([moq_net::track::Start::Oldest.into()]);
		let track = broadcast.track(&name).unwrap().subscribe(subscription).await.unwrap();
		let mut packets = moq_mux::container::Consumer::new(track, wire);
		let mut count = 0;
		let mut ended = false;
		while let Some(packet) = packets.read().await.unwrap() {
			match packet {
				moq_mux::container::Read::Frame { frame, .. } => {
					assert!(!ended, "the track ended after {count}");
					let at = Duration::try_from(frame.timestamp).unwrap();
					progress.reached(at);
					count += 1;
					kio::clock::sleep_until(start.saturating_add(at)).await;
					// One decoder hangs for far longer than is read ahead.
					if stall && count == 100 {
						kio::clock::sleep_until(kio::clock::now().saturating_add(Duration::from_secs(20))).await;
					}
				}
				moq_mux::container::Read::Gap { .. } => panic!("a packet was lost after {count}"),
				moq_mux::container::Read::End { .. } => ended = true,
				other => panic!("unexpected {other:?}"),
			}
		}
		progress.finished();
		count
	};
	let (video, config) = clip.video.clone().unwrap();
	let pictures = read(
		Reference::track(&config, &video).to_string(),
		Wire::try_from(&config).unwrap(),
		clip.video_read.clone(),
		true,
	);
	let (audio, config) = clip.audio.clone().unwrap();
	let sounds = read(
		Reference::track(&config, &audio).to_string(),
		Wire::try_from(&config).unwrap(),
		clip.audio_read.clone(),
		false,
	);
	let (done, pictures, sounds) = tokio::join!(clip.stream.pump(start, Duration::ZERO), pictures, sounds);
	assert_eq!((pictures, sounds), (600, 3_000));
	let done = done.unwrap();
	assert!(done.finished());
	assert!(
		pool.used() < before + (pool.charged() - before) / 2,
		"what was read went"
	);
}
