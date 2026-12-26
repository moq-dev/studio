//! The channel between the studio and its helper on Windows, whose sockets
//! carry no handles and give no pair: two pipes, which the helper is started
//! with as its stdin and stdout.

use std::convert::Infallible;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::protocol::{decode, encode};

/// What rides with a message: nothing, since a pipe carries no handles.
pub(crate) type BorrowedFd<'a> = &'a Infallible;

/// One end of the channel.
///
/// Sending takes `&self`; receiving is for one thread.
pub(crate) struct Channel {
	reader: PipeReader,
	/// The one handle on this direction, shared by every clone so that
	/// [`hang_up`](Self::hang_up) ends it: a pipe has no `shutdown`. `None`
	/// once hung up.
	writer: Arc<Mutex<Option<PipeWriter>>>,
}

impl Channel {
	fn new(reader: PipeReader, writer: PipeWriter) -> Self {
		Self {
			reader,
			writer: Arc::new(Mutex::new(Some(writer))),
		}
	}

	/// Two ends of one channel.
	pub fn pair() -> io::Result<(Self, Self)> {
		let (ours, theirs) = (io::pipe()?, io::pipe()?);
		Ok((Self::new(ours.0, theirs.1), Self::new(theirs.0, ours.1)))
	}

	/// Start `command` with this end as its stdin and stdout, which
	/// [`inherited`](Self::inherited) takes there.
	pub fn spawn(self, command: &mut Command) -> io::Result<Child> {
		let writer = self.writer.lock().unwrap().take().ok_or(io::ErrorKind::BrokenPipe)?;
		command.stdin(self.reader).stdout(writer).spawn()
	}

	/// The end this process was started with, leaving its own processes a
	/// harmless stdin and stdout instead.
	#[cfg(feature = "cef")]
	pub fn inherited() -> io::Result<Self> {
		use windows_sys::Win32::System::Console::{STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

		let reader = take_std(STD_INPUT_HANDLE, std::fs::File::open("NUL")?)?;
		let null = std::fs::OpenOptions::new().write(true).open("NUL")?;
		let writer = take_std(STD_OUTPUT_HANDLE, null)?;
		Ok(Self::new(reader.into(), writer.into()))
	}

	/// End this direction for the peer, though other clones stay open.
	pub fn hang_up(&self) {
		*self.writer.lock().unwrap() = None;
	}

	/// Another handle on the same pipes, so one thread can send while another
	/// receives.
	pub fn try_clone(&self) -> io::Result<Self> {
		Ok(Self {
			reader: self.reader.try_clone()?,
			writer: self.writer.clone(),
		})
	}

	/// Send `bytes` as they are, for a peer that breaks the protocol.
	#[cfg(test)]
	pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
		self.writer.lock().unwrap().as_mut().unwrap().write_all(bytes)
	}

	/// Send `message`.
	pub fn send<T: Serialize>(&self, message: &T, _: &[BorrowedFd<'_>]) -> io::Result<()> {
		let bytes = encode(message)?;
		let mut writer = self.writer.lock().unwrap();
		writer.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.write_all(&bytes)
	}

	/// The next message, or `None` once the peer has closed the channel.
	pub fn recv<T: DeserializeOwned>(&self) -> io::Result<Option<(T, Vec<Infallible>)>> {
		let mut length = [0u8; 4];
		let mut read = 0;
		while read < length.len() {
			match (&self.reader).read(&mut length[read..]) {
				Ok(0) if read == 0 => return Ok(None),
				Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
				Ok(bytes) => read += bytes,
				Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
				Err(err) => return Err(err),
			}
		}
		Ok(Some((decode(length, &self.reader)?, Vec::new())))
	}
}

/// Take this process's standard handle `which`, putting `null` in its place.
/// No process started from here on inherits the one taken, so the channel ends
/// with this process.
#[cfg(feature = "cef")]
fn take_std(which: u32, null: std::fs::File) -> io::Result<std::os::windows::io::OwnedHandle> {
	use std::os::windows::io::{FromRawHandle, IntoRawHandle, OwnedHandle};

	use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation};
	use windows_sys::Win32::System::Console::{GetStdHandle, SetStdHandle};

	// SAFETY: plain calls. The handle is the one this process was started
	// with, taken once, before anything else uses it, and the null device's is
	// left open for as long as the process may use it.
	unsafe {
		let handle = GetStdHandle(which);
		if handle.is_null() || handle == INVALID_HANDLE_VALUE {
			return Err(io::ErrorKind::NotFound.into());
		}
		if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0 || SetStdHandle(which, null.into_raw_handle()) == 0
		{
			return Err(io::Error::last_os_error());
		}
		Ok(OwnedHandle::from_raw_handle(handle))
	}
}
