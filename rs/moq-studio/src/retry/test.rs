use super::*;

#[test]
fn delays_grow_to_the_cap_and_reset_after_a_healthy_session() {
	let mut retry = Retry::default();
	let policy = Backoff::default();
	let delays: Vec<_> = (0..10).map(|_| retry.next(Duration::ZERO)).collect();
	assert_eq!(delays[0], policy.initial);
	assert!(delays.is_sorted());
	assert_eq!(delays.last().copied(), policy.max);
	assert_eq!(retry.next(policy.healthy), policy.initial);
}
