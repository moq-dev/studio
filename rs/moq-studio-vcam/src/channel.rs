//! The producer claims a slot only when it has both a request and permission
//! to write. A late completion remains readable after a caller times out.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::MediaFoundation::MF_E_NOT_INITIALIZED;
use windows::Win32::System::Threading::{
	CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{Error, PCWSTR, Result};

use super::{ObjectSecurity, err, wide};

pub struct Channel {
	request: Arc<OwnedHandle>,
	free: Arc<OwnedHandle>,
	ready: Arc<OwnedHandle>,
}

fn raw(handle: &OwnedHandle) -> HANDLE {
	HANDLE(handle.as_raw_handle())
}

impl Channel {
	pub fn pair() -> Result<[Self; 2]> {
		Ok([
			Self::new(r"Global\moq-studio-vcam-0")?,
			Self::new(r"Global\moq-studio-vcam-1")?,
		])
	}

	fn new(prefix: &str) -> Result<Self> {
		let security = ObjectSecurity::new()?;
		let event = |name: &str, initial: bool| {
			let name = wide(&format!("{prefix}-{name}"));
			let handle = unsafe { CreateEventW(Some(security.pointer()), false, initial, PCWSTR(name.as_ptr()))? };
			Ok::<_, Error>(unsafe { OwnedHandle::from_raw_handle(handle.0) })
		};
		Ok(Self {
			request: Arc::new(event("request", false)?),
			free: Arc::new(event("free", true)?),
			ready: Arc::new(event("ready", false)?),
		})
	}

	/// Wait-all consumes neither event unless both are signaled.
	pub fn claim(&self) -> Result<bool> {
		match unsafe { WaitForMultipleObjects(&[raw(&self.request), raw(&self.free)], true, 0) } {
			WAIT_TIMEOUT => Ok(false),
			WAIT_OBJECT_0 => Ok(true),
			_ => Err(Error::from_thread()),
		}
	}

	pub fn publish(&self) -> Result<()> {
		unsafe { SetEvent(raw(&self.ready)) }
	}

	pub fn cancel(&self) -> Result<()> {
		unsafe {
			ResetEvent(raw(&self.ready))?;
			SetEvent(raw(&self.free))?;
			SetEvent(raw(&self.request))
		}
	}

	fn read(&self, wait: u32) -> Result<Option<Read>> {
		match unsafe { WaitForSingleObject(raw(&self.ready), wait) } {
			WAIT_TIMEOUT => Ok(None),
			WAIT_OBJECT_0 => Ok(Some(Read {
				free: self.free.clone(),
			})),
			_ => Err(Error::from_thread()),
		}
	}

	pub(crate) fn sample(&self) -> Result<Read> {
		if let Some(read) = self.read(0)? {
			return Ok(read);
		}
		unsafe { SetEvent(raw(&self.request))? };
		self.read(1000)?.ok_or_else(|| err(MF_E_NOT_INITIALIZED))
	}
}

pub(crate) struct Read {
	free: Arc<OwnedHandle>,
}

impl Drop for Read {
	fn drop(&mut self) {
		let _ = unsafe { SetEvent(raw(&self.free)) };
	}
}

#[cfg(test)]
#[path = "channel/test.rs"]
mod test;
