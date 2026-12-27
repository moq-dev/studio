use super::*;

/// Exhaust all transitions between software and accelerated callbacks. A
/// closed answer channel stands in for a completion that hasn't happened:
/// an accelerated callback must never succeed with that answer missing.
#[test]
fn a_loan_needs_its_own_completion_even_after_a_software_paint() {
	for previous in [false, true] {
		for software in [false, true] {
			let needed = usize::from(previous) + usize::from(!software);
			for answers in 0..=needed {
				let (tx, rx) = mpsc::channel();
				let mut paints = Painted {
					answers: rx,
					pending: false,
				};
				if previous {
					paints.wait(true).unwrap();
				}
				for _ in 0..answers {
					tx.send(()).unwrap();
				}
				drop(tx);
				assert_eq!(paints.wait(software).is_ok(), answers == needed);
			}
		}
	}
}
