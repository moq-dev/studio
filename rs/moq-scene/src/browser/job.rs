//! The job object a helper runs in on Windows, which has no process groups:
//! every process CEF starts joins it, and Windows ends them all once the
//! studio, which holds the job's one handle, ends it or dies.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;

use windows_sys::Win32::System::JobObjects::{
	AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
	JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
	TerminateJobObject,
};

pub(super) struct Job(OwnedHandle);

impl Job {
	/// An empty job. No child inherits its handle, so it closes with the
	/// studio however the studio ends.
	pub fn new() -> io::Result<Self> {
		// SAFETY: no security attributes, which leaves the handle
		// uninheritable, and no name.
		let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
		if handle.is_null() {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: just created, and owned here alone.
		let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
		let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
		limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
		// SAFETY: `limits` is what this class of information takes, with its
		// size.
		check(unsafe {
			SetInformationJobObject(
				job.0.as_raw_handle(),
				JobObjectExtendedLimitInformation,
				(&raw const limits).cast(),
				size_of_val(&limits) as u32,
			)
		})?;
		Ok(job)
	}

	/// Put `child`, and every process it starts from here on, in the job.
	pub fn assign(&self, child: &Child) -> io::Result<()> {
		// SAFETY: both handles are open.
		check(unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) })
	}

	/// End every process in the job.
	pub fn kill(&self) -> io::Result<()> {
		// SAFETY: the handle is open.
		check(unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) })
	}
}

fn check(succeeded: i32) -> io::Result<()> {
	match succeeded {
		0 => Err(io::Error::last_os_error()),
		_ => Ok(()),
	}
}
