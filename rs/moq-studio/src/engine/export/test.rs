use super::*;

#[test]
fn searches_every_ring_slot() {
	let slots: Vec<_> = (0..9).map(|_| Arc::new(())).collect();
	let held: Vec<_> = slots[..5].to_vec();
	assert_eq!(reusable_slot(&slots, 0), Some(5));
	drop(held);
	assert_eq!(reusable_slot(&slots, 5), Some(5));
}
