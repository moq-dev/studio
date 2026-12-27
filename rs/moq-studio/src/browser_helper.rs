//! CEF's Windows sandbox bootstrap DLL.

#![cfg(all(windows, feature = "cef"))]

use std::ffi::c_void;

/// Entry point called by CEF's `bootstrap.exe`, which supplies the sandbox
/// information object used by every CEF process.
#[unsafe(no_mangle)]
unsafe extern "C" fn RunWinMain(
	_instance: *mut c_void,
	_command_line: *mut u16,
	_show: i32,
	sandbox: *mut c_void,
	_version: *mut c_void,
) -> i32 {
	// SAFETY: CEF's bootstrap owns the sandbox data throughout this call.
	unsafe { moq_scene::browser::bootstrap(sandbox) }
}
