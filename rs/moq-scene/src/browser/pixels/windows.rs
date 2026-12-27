//! An unnamed, pagefile-backed section. The helper owns the only writable
//! view. The studio opens a read-only view on its duplicate of the handle.

use std::os::windows::io::AsRawHandle;
pub(crate) use std::os::windows::io::OwnedHandle as Descriptor;

use windows_sys::Win32::System::Memory::{
	FILE_MAP, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
};

pub(super) struct Map(MEMORY_MAPPED_VIEW_ADDRESS);

// SAFETY: a view is process-wide. Access to the bytes requires unsafe
// code and the paint protocol excludes concurrent access to each slot.
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

impl Map {
	fn new(fd: &Descriptor, len: usize, access: FILE_MAP) -> std::io::Result<Self> {
		// SAFETY: only map a checked size. A shorter section fails here.
		let view = unsafe { MapViewOfFile(fd.as_raw_handle(), access, 0, 0, len) };
		if view.Value.is_null() {
			return Err(std::io::Error::last_os_error());
		}
		Ok(Self(view))
	}

	pub fn as_ptr(&self) -> *const u8 {
		self.0.Value.cast()
	}

	#[cfg(any(feature = "cef", test))]
	pub fn as_mut_ptr(&mut self) -> *mut u8 {
		self.0.Value.cast()
	}
}

impl Drop for Map {
	fn drop(&mut self) {
		// SAFETY: this view is ours and no slot is borrowed past drop.
		unsafe { UnmapViewOfFile(self.0) };
	}
}

#[cfg(any(feature = "cef", test))]
pub(super) fn create(len: usize) -> std::io::Result<(Descriptor, Map)> {
	use std::os::windows::io::FromRawHandle;
	use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
	use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, PAGE_READWRITE};

	// SAFETY: a new, unnamed section with no backing file. Two BGRA
	// images of MAX_SIDE squared fit in the low size word.
	let handle = unsafe {
		CreateFileMappingW(
			INVALID_HANDLE_VALUE,
			std::ptr::null(),
			PAGE_READWRITE,
			0,
			len as u32,
			std::ptr::null(),
		)
	};
	if handle.is_null() {
		return Err(std::io::Error::last_os_error());
	}
	// SAFETY: this call created the only handle and transferred ownership.
	let fd = unsafe { Descriptor::from_raw_handle(handle) };
	let map = Map::new(&fd, len, FILE_MAP_WRITE)?;
	Ok((fd, map))
}

pub(super) fn open(fd: &Descriptor, len: usize) -> Result<Map, String> {
	Map::new(fd, len, FILE_MAP_READ).map_err(|err| format!("cannot map browser damage: {err}"))
}
