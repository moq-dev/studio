use super::*;

#[test]
fn searches_every_ring_slot() {
	let slots: Vec<_> = (0..9).map(|_| Arc::new(())).collect();
	let held: Vec<_> = slots[..5].to_vec();
	assert_eq!(reusable_slot(&slots, 0), Some(5));
	drop(held);
	assert_eq!(reusable_slot(&slots, 5), Some(5));
}

#[test]
fn route_slot_claims_invalidate_the_other_route() {
	let mut pool = Pool {
		current: Some(2),
		off_air: Some(1),
		..Default::default()
	};

	claim_slot(&mut pool, 1, true);
	assert_eq!(pool.off_air, Some(1));
	assert_eq!(pool.current, Some(2));
	claim_slot(&mut pool, 2, false);
	assert_eq!(pool.current, Some(2));
	assert_eq!(pool.off_air, Some(1));
	claim_slot(&mut pool, 1, false);
	assert_eq!(pool.current, Some(1));
	assert_eq!(pool.off_air, None);
}
