use super::*;

/// Exercise actual decoder reads through several windows before a loop,
/// stop, and cue. A stale picture or skipped group breaks the exact stamps.
#[tokio::test(start_paused = true)]
async fn a_stream_refills_loops_stops_and_cues_from_zero() {
	local(async {
		let dir = tempfile::tempdir().unwrap();
		let (context, _origin) = context(dir.path());
		let mut sources = Sources::new(context);
		let bytes = crate::media::test::silent(12);
		let collection = media(dir.path(), &[("long.mkv", &bytes, true, false)]);
		let drivers = sources.sync(&collection);
		start(&sources, drivers).await;
		let feed = sources.get("long.mkv").unwrap();
		let (first, begin) = shown(feed).await;
		for index in 1..=130 {
			until_time(begin.saturating_add(Duration::from_millis(index * 100))).await;
			let (stamp, _) = shown(feed).await;
			assert_eq!(
				elapsed(stamp).unwrap() - elapsed(first).unwrap(),
				Duration::from_millis((index % 120) * 100)
			);
		}
		assert_eq!(feed.run().ended, Some(begin.saturating_add(Duration::from_secs(12))));
		feed.stop().unwrap();
		until_status(&sources, "long.mkv", Status::Ended).await;
		assert!(feed.take().unwrap().cleared);
		feed.play().unwrap();
		assert_eq!(shown(feed).await.0, first);
		feed.play().unwrap();
		assert_eq!(shown(feed).await.0, first);
		assert_eq!(feed.run().play, 2);
	})
	.await;
}
