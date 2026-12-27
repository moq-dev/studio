use super::*;

#[test]
fn independent_slots_allow_progress_while_the_first_read_is_held() -> Result<()> {
	let prefix = format!(r"Local\studio-pair-{}", std::process::id());
	let slots = [
		Channel::new(&format!("{prefix}-0"))?,
		Channel::new(&format!("{prefix}-1"))?,
	];
	for slot in &slots {
		unsafe { SetEvent(raw(&slot.request))? };
		assert!(slot.claim()?);
		slot.publish()?;
	}
	let first = slots[0].sample()?;
	let second = slots[1].sample()?;
	for slot in &slots {
		unsafe { SetEvent(raw(&slot.request))? };
		assert!(!slot.claim()?);
	}
	drop(second);
	assert!(slots[1].claim()?);
	assert!(!slots[0].claim()?);
	drop(first);
	assert!(slots[0].claim()?);
	Ok(())
}

#[test]
fn held_and_queued_slots_cannot_be_overwritten() -> Result<()> {
	let prefix = format!(r"Local\studio-test-{}", std::process::id());
	let writer = Channel::new(&prefix)?;
	let reader = Channel::new(&prefix)?;
	assert!(!writer.claim()?);
	unsafe { SetEvent(raw(&reader.request))? };
	assert!(writer.claim()?);
	unsafe { SetEvent(raw(&reader.request))? };
	assert!(!writer.claim()?);
	writer.publish()?;
	assert!(!writer.claim()?);
	let held = reader.sample()?;
	assert!(!writer.claim()?);
	drop(held);
	assert!(writer.claim()?);
	writer.cancel()?;
	assert!(writer.claim()?);
	writer.publish()?;
	drop(reader.sample()?);
	assert!(!writer.claim()?);
	Ok(())
}
