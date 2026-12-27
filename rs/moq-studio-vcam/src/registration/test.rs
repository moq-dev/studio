use super::*;

#[test]
fn staged_file_names_are_bounded_to_the_directory() {
	let directory = PathBuf::from(r"C:\Program Files\kixel.live Studio Camera");
	let path = directory.join("moq_studio_vcam-0123456789abcdef0123456789abcdef.dll");
	assert!(is_staged(&path, &directory));
	assert!(!is_staged(&directory.join("moq_studio_vcam-old.dll"), &directory));
	assert!(!is_staged(
		&directory
			.join("nested")
			.join("moq_studio_vcam-0123456789abcdef0123456789abcdef.dll"),
		&directory
	));
}

#[test]
fn verify_owner_protection_and_exact_permissions() -> Result<()> {
	let trusted = ObjectSecurity::from_sddl(STAGING_ACL)?;
	assert!(matches_security(trusted.descriptor, trusted.descriptor)?);
	for changed in [
		STAGING_ACL.replace("O:BA", "O:BU"),
		STAGING_ACL.replace("D:P", "D:"),
		STAGING_ACL.replace("FRFX;;;BU", "FA;;;BU"),
		STAGING_ACL.replace("FRFX;;;LS", "FA;;;LS"),
	] {
		let unsafe_acl = ObjectSecurity::from_sddl(&changed)?;
		assert!(!matches_security(unsafe_acl.descriptor, trusted.descriptor)?);
	}
	Ok(())
}

#[test]
fn failed_registration_preserves_old_copy_and_success_prunes_only_generations() -> Result<()> {
	let temp = tempfile::tempdir()?;
	let dir = temp.path();
	let source = dir.join(DLL);
	let old = dir.join(staged_name()?);
	let other = dir.join("moq_studio_vcam-unrelated.dll");
	let folder = dir.join(staged_name()?);
	fs::write(&old, b"old")?;
	fs::write(&source, b"new")?;
	fs::write(&other, b"unrelated")?;
	fs::create_dir(&folder)?;
	// Exercise CreateFileW and the same rollback logic without touching HKLM.
	let security = ObjectSecurity::from_sddl("D:P(A;;FA;;;OW)(A;;FA;;;SY)")?;
	let mut attempted = None;
	let result = stage(dir, &source, &security, |candidate| {
		attempted = Some(candidate.to_owned());
		assert_eq!(fs::read(candidate)?, b"new");
		assert!(old.exists());
		Err(err(E_ACCESSDENIED))
	});
	assert_eq!(result.unwrap_err().code(), E_ACCESSDENIED);
	assert!(!attempted.unwrap().exists());
	assert!(old.exists());
	let mut current = None;
	stage(dir, &source, &security, |candidate| {
		assert!(old.exists());
		assert!(is_staged(candidate, dir));
		current = Some(candidate.to_owned());
		Ok(())
	})?;
	let current = current.unwrap();
	assert!(!old.exists());
	assert_eq!(fs::read(&current)?, b"new");
	remove_stale(dir, None)?;
	assert!(!current.exists());
	assert!(source.exists() && other.exists() && folder.is_dir());
	Ok(())
}

#[test]
fn package_digest_detects_same_size_replacement_and_missing_pin() -> Result<()> {
	let temp = tempfile::tempdir()?;
	let source = temp.path().join(DLL);
	fs::write(&source, b"abc")?;
	let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
	verify(&source, Some(hash))?;
	assert!(verify(&source, None).is_err());
	fs::write(&source, b"abd")?;
	assert!(verify(&source, Some(hash)).is_err());
	Ok(())
}

#[test]
fn legacy_cleanup_removes_only_staged_dlls() -> Result<()> {
	let temp = tempfile::tempdir()?;
	let stale = temp.path().join("moq_studio_vcam-123.dll");
	let unrelated = temp.path().join("keep.dll");
	let wrong_extension = temp.path().join("moq_studio_vcam-123.exe");
	fs::write(&stale, b"old")?;
	fs::write(&unrelated, b"keep")?;
	fs::write(&wrong_extension, b"keep")?;
	remove_legacy_staged_in(temp.path())?;
	assert!(!stale.exists());
	assert!(unrelated.exists());
	assert!(wrong_extension.exists());
	Ok(())
}
