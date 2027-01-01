use super::*;
use futures_util::FutureExt;
use moq_net::{Timestamp, frame::Frame};

#[tokio::test(start_paused = true)]
async fn discontinuity_then_new_group() {
	let source = broadcast::Info::new().produce();
	let track = source
		.create_track(
			"video",
			track::Info::default().with_timescale(moq_net::Timescale::MICRO),
		)
		.unwrap();
	let out = broadcast::Info::new().produce();
	let mut requests = out.requests();
	let pending = out.consume().track("video").unwrap().subscribe(None);
	let forwarder = tokio::spawn(forward(track.consume(), requests.requested_track().await.unwrap()));
	let mut reader = pending.await.unwrap();
	let frame = |at, payload: &'static str| Frame::new(Timestamp::from_micros(at).unwrap(), payload);
	#[expect(deprecated, reason = "an idle encoder deliberately omits the span")]
	track.append_group(frame(1, "idle")).unwrap().finish().unwrap();
	let mut idle = reader.recv_group().await.unwrap().unwrap();
	assert_eq!(idle.read_frame().await.unwrap().unwrap().payload, "idle");
	assert!(idle.read_frame().await.unwrap().is_none());
	assert_eq!(idle.end(), None);
	let mut group = track.append_group(frame(3, "keyframe")).unwrap();
	group.write_frame(frame(4, "delta")).unwrap();
	group.finish_at(5).unwrap();
	let mut received = reader.recv_group().await.unwrap().unwrap();
	for (at, expected) in [(3, "keyframe"), (4, "delta")] {
		let actual = received.read_frame().await.unwrap().unwrap();
		assert_eq!(actual.timestamp, Timestamp::from_micros(at).unwrap());
		assert_eq!(actual.payload, expected);
	}
	assert!(received.read_frame().await.unwrap().is_none());
	assert_eq!(received.end(), Some(5));
	drop(reader);
	forwarder.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn dropped_demand_cancels_pending_subscription() {
	let source = broadcast::Info::new().produce();
	let mut upstream = source.requests();
	let out = broadcast::Info::new().produce();
	let mut requests = out.requests();
	let pending = out.consume().track("video").unwrap().subscribe(None);
	let mut task = std::pin::pin!(forward(
		source.consume().track("video").unwrap(),
		requests.requested_track().await.unwrap()
	));
	assert!(task.as_mut().now_or_never().is_none());
	let request = upstream.requested_track().await.unwrap();
	assert!(request.demand().wanted());
	drop(pending);
	task.now_or_never()
		.expect("stopped without upstream answering")
		.unwrap();
	assert!(!request.demand().wanted());
}

#[tokio::test(start_paused = true)]
async fn removed_track_is_no_longer_served() {
	let mut source = broadcast::Info::new().produce();
	let mut catalog = moq_mux::catalog::Producer::new(&mut source, Default::default()).unwrap();
	let track = source.create_track("video", None).unwrap();
	catalog
		.mutate(
			|c| {
				c.video.renditions.insert(
					"video".into(),
					hang::catalog::VideoConfig::new("avc3.42c01f".parse::<hang::catalog::VideoCodec>().unwrap()),
				);
			},
			None,
		)
		.unwrap();
	let origin = moq_tokio::origin::spawn();
	let (listed, mut observe) = watch::channel(None);
	let clock = catalog.clock();
	let consumer = source.consume();
	let serve = publish(&origin, &consumer, &clock, &listed);
	let inspect = async {
		let published = observe.wait_for(Option::is_some).await.unwrap().clone().unwrap();
		let mut updates = moq_mux::catalog::Consumer::<()>::new(&published, moq_mux::catalog::CatalogFormat::Hang)
			.await
			.unwrap();
		assert!(
			updates
				.next()
				.await
				.unwrap()
				.unwrap()
				.value
				.video
				.renditions
				.contains_key("video")
		);
		catalog.mutate(|c| c.video.renditions.clear(), None).unwrap();
		assert!(updates.next().await.unwrap().unwrap().value.video.renditions.is_empty());
		let result = published.track("video").unwrap().subscribe(None).await;
		assert!(matches!(
			result,
			Err(moq_net::Error::Stream(moq_net::StreamError::NotFound))
		));
		assert!(!track.demand().wanted());
		catalog.finish().unwrap();
	};
	let (result, ()) = tokio::join!(serve, inspect);
	result.unwrap();
}
