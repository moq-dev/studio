use super::*;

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
