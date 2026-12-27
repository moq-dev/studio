use memmap2::MmapOptions;
pub(super) use memmap2::MmapRaw as Map;
pub(crate) use std::os::fd::OwnedFd as Descriptor;

#[cfg(all(any(feature = "cef", test), target_os = "linux"))]
fn allocate() -> std::io::Result<Descriptor> {
	Ok(rustix::fs::memfd_create(
		"moq-browser",
		rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
	)?)
}

#[cfg(all(any(feature = "cef", test), target_os = "macos"))]
fn allocate() -> std::io::Result<Descriptor> {
	use rustix::shm::{self, Mode, OFlags};

	// Only CEF's UI thread allocates. Unlink before handing out the fd.
	let name = format!("/moq-browser-{}", std::process::id());
	let fd = shm::open(
		&name,
		OFlags::CREATE | OFlags::EXCL | OFlags::RDWR,
		Mode::RUSR | Mode::WUSR,
	)?;
	shm::unlink(&name)?;
	Ok(fd)
}

#[cfg(any(feature = "cef", test))]
pub(super) fn create(len: usize) -> std::io::Result<(Descriptor, Map)> {
	let fd = allocate()?;
	rustix::fs::ftruncate(&fd, len as u64)?;
	#[cfg(target_os = "linux")]
	{
		use rustix::fs::{SealFlags, fcntl_add_seals};
		fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW)?;
	}
	let map = MmapOptions::new().len(len).map_raw(&fd)?;

	Ok((fd, map))
}

pub(super) fn open(fd: &Descriptor, len: usize) -> Result<Map, String> {
	// Darwin rounds POSIX shm objects up to whole pages. Map only
	// the two checked images, regardless of the reported size.
	if rustix::fs::fstat(fd).map_err(|err| err.to_string())?.st_size < len as i64 {
		return Err("wrong browser shared memory size".into());
	}
	let map = MmapOptions::new()
		.len(len)
		.map_raw_read_only(fd)
		.map_err(|err| err.to_string())?;

	Ok(map)
}
