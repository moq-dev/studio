//! The channel between the studio and its helper on Linux and macOS: a Unix
//! stream socket, which the helper is started with as its stdin.

use std::io::{self, IoSlice, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

use rustix::net::{
	RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::protocol::{MAX_PLANES, decode, encode, invalid};

/// How every message is sent: never raising `SIGPIPE` on a closed socket.
/// macOS has no such flag, and Rust ignores the signal there anyway.
#[cfg(target_os = "linux")]
const SEND: SendFlags = SendFlags::NOSIGNAL;
#[cfg(not(target_os = "linux"))]
const SEND: SendFlags = SendFlags::empty();

/// How every message is received: descriptors closed on exec, so no helper
/// inherits another's. On macOS we set it on receipt instead.
#[cfg(target_os = "linux")]
const RECV: RecvFlags = RecvFlags::CMSG_CLOEXEC;
#[cfg(not(target_os = "linux"))]
const RECV: RecvFlags = RecvFlags::empty();

/// One end of the channel.
///
/// Sending takes `&self`, so a caller sending from several threads holds a
/// lock around each [`send`](Self::send); receiving is for one thread.
pub(crate) struct Channel {
	socket: UnixStream,
}

impl Channel {
	pub fn new(socket: UnixStream) -> Self {
		Self { socket }
	}

	/// Two ends of one channel.
	pub fn pair() -> io::Result<(Self, Self)> {
		let (ours, theirs) = UnixStream::pair()?;
		Ok((Self::new(ours), Self::new(theirs)))
	}

	/// Start `command` with this end as its stdin, which
	/// [`inherited`](Self::inherited) takes there.
	pub fn spawn(self, command: &mut Command) -> io::Result<Child> {
		command.stdin(OwnedFd::from(self.socket)).stdout(Stdio::null()).spawn()
	}

	/// The end this process was started with, leaving its own processes a
	/// harmless stdin instead.
	#[cfg(feature = "cef")]
	pub fn inherited() -> io::Result<Self> {
		let socket = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stdin(), 3)?;
		rustix::stdio::dup2_stdin(std::fs::File::open("/dev/null")?)?;
		Ok(Self::new(UnixStream::from(socket)))
	}

	/// End this direction for the peer, though other handles stay open.
	pub fn hang_up(&self) {
		let _ = rustix::net::shutdown(&self.socket, rustix::net::Shutdown::Write);
	}

	/// Interrupt both the reader and writer after killing a stuck helper.
	pub fn shutdown(&self) {
		let _ = self.socket.shutdown(std::net::Shutdown::Both);
	}

	/// Another handle on the same socket, so one thread can send while
	/// another receives.
	pub fn try_clone(&self) -> io::Result<Self> {
		Ok(Self::new(self.socket.try_clone()?))
	}

	/// Send `bytes` as they are, for a peer that breaks the protocol.
	#[cfg(test)]
	pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
		(&self.socket).write_all(bytes)
	}

	/// Send `message` with `fds` attached.
	pub fn send<T: Serialize>(&self, message: &T, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
		assert!(fds.len() <= MAX_PLANES, "more descriptors than a message carries");
		let bytes = encode(message)?;

		let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PLANES))];
		let mut control = SendAncillaryBuffer::new(&mut space);
		if !fds.is_empty() {
			let pushed = control.push(SendAncillaryMessage::ScmRights(fds));
			assert!(pushed, "the control buffer holds every descriptor");
		}
		// The descriptors go with the first byte sent; a short send leaves the
		// rest for a plain write.
		let sent = rustix::net::sendmsg(&self.socket, &[IoSlice::new(&bytes)], &mut control, SEND)?;
		(&self.socket).write_all(&bytes[sent..])
	}

	/// The next message and the descriptors that came with it, or `None` once
	/// the peer has closed the socket.
	pub fn recv<T: DeserializeOwned>(&self) -> io::Result<Option<(T, Vec<OwnedFd>)>> {
		let mut length = [0u8; 4];
		let mut read = 0;
		let mut fds = Vec::new();
		while read < length.len() {
			let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PLANES))];
			let mut control = RecvAncillaryBuffer::new(&mut space);
			let received = rustix::net::recvmsg(
				&self.socket,
				&mut [IoSliceMut::new(&mut length[read..])],
				&mut control,
				RECV,
			)?;
			for message in control.drain() {
				if let RecvAncillaryMessage::ScmRights(received) = message {
					for fd in received {
						#[cfg(target_os = "macos")]
						rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
						fds.push(fd);
					}
				}
			}
			if received.flags.contains(rustix::net::ReturnFlags::CTRUNC) {
				return Err(invalid("more descriptors than a message carries"));
			}
			match received.bytes {
				0 if read == 0 => return Ok(None),
				0 => return Err(io::ErrorKind::UnexpectedEof.into()),
				bytes => read += bytes,
			}
		}

		let message = decode(length, &self.socket)?;
		Ok(Some((message, fds)))
	}
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use std::os::fd::AsFd;

	use super::*;
	use crate::browser::protocol::{Event, Format, Layer, Plane, Texture};

	/// Descriptors arrive with the message they were sent with, not the one
	/// before or after, however the stream splits.
	#[test]
	fn descriptors_ride_with_their_message() {
		let (studio, helper) = Channel::pair().unwrap();
		let texture = Texture {
			width: 1280,
			height: 720,
			format: Format::Bgra,
			modifier: 0,
			planes: vec![Plane {
				stride: 1280 * 4,
				offset: 0,
				size: 1280 * 720 * 4,
			}],
		};
		let file = tempfile::tempfile().unwrap();
		helper.send(&Event::Audio(1, 20, vec![0.5; 3]), &[]).unwrap();
		helper
			.send(&Event::Texture(1, 7, Layer::View, texture.clone()), &[file.as_fd()])
			.unwrap();
		helper.send(&Event::Failed(1, "gone".into()), &[]).unwrap();
		drop(helper);

		let (event, fds) = studio.recv::<Event>().unwrap().unwrap();
		assert_eq!(event, Event::Audio(1, 20, vec![0.5; 3]));
		assert!(fds.is_empty());

		let (event, fds) = studio.recv::<Event>().unwrap().unwrap();
		assert_eq!(event, Event::Texture(1, 7, Layer::View, texture));
		assert_eq!(fds.len(), 1);
		let ours = rustix::fs::fstat(&fds[0]).unwrap();
		let theirs = rustix::fs::fstat(&file).unwrap();
		assert_eq!(
			(ours.st_dev, ours.st_ino),
			(theirs.st_dev, theirs.st_ino),
			"the same file"
		);

		let (event, fds) = studio.recv::<Event>().unwrap().unwrap();
		assert_eq!(event, Event::Failed(1, "gone".into()));
		assert!(fds.is_empty());

		assert!(studio.recv::<Event>().unwrap().is_none(), "closed");
	}
}
