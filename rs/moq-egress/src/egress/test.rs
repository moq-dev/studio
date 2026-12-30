use super::*;

#[test]
fn only_bounded_keyed_fingerprints_survive_rotation() {
	let proven = Proven::default();
	let other = Proven::default();
	let endpoints: Vec<_> = (0..PROVEN_CAPACITY * 4)
		.map(|i| {
			let secret = format!("rotated-secret-{i}");
			if i % 2 == 0 {
				Endpoint::rtmp("rtmps://example.org/live".parse().unwrap(), secret).unwrap()
			} else {
				Endpoint::whip(format!("https://example.org/whip?key={secret}").parse().unwrap()).unwrap()
			}
		})
		.collect();

	for (i, endpoint) in endpoints.iter().enumerate() {
		assert!(!proven.check(endpoint, false));
		assert!(proven.check(endpoint, true));
		assert!(proven.check(endpoint, true));
		assert!(proven.check(&endpoint.clone(), false));
		assert!(!other.check(endpoint, false));
		if i >= PROVEN_CAPACITY {
			assert!(!proven.check(&endpoints[i - PROVEN_CAPACITY], false));
		}

		// Check the entire retained representation. Endpoint's Debug already hides secrets.
		let Proven { key, recent } = &proven;
		let recent = recent.lock().unwrap();
		let fingerprints: &VecDeque<u64> = &recent;
		assert_eq!(fingerprints.len(), (i + 1).min(PROVEN_CAPACITY));
		assert_eq!(fingerprints.back(), Some(&key.hash_one(endpoint)));
		assert_ne!(key.hash_one(endpoint), other.key.hash_one(endpoint));
	}

	// A fresh success protects the oldest entry. Looking up the next one does not.
	let oldest = endpoints.len() - PROVEN_CAPACITY;
	assert!(proven.check(&endpoints[oldest], true));
	assert!(proven.check(&endpoints[oldest + 1], false));
	assert!(proven.check(&endpoints[0], true));
	assert!(proven.check(&endpoints[oldest], false));
	assert!(!proven.check(&endpoints[oldest + 1], false));
}
