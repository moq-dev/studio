//! In-process COM registration for the current user, and a narrow UAC helper
//! for the Frame Server service. Only the packaged helper can install a DLL
//! on Studio's behalf. Its expected digest is fixed when the installer builds.
use std::ffi::OsString;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{
	CO_E_SERVER_EXEC_FAILURE, E_ACCESSDENIED, E_INVALIDARG, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
	ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, GENERIC_WRITE, HLOCAL, HMODULE, LocalFree, REGDB_E_CLASSNOTREG,
	S_OK, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{
	DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
	IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, WinBuiltinAdministratorsSid,
};
use windows::Win32::Storage::FileSystem::{
	CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
	FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_NONE, FILE_SHARE_READ,
	MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW,
};
use windows::Win32::System::Com::{CoCreateGuid, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::{
	GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
	GetModuleHandleExW,
};
use windows::Win32::System::Registry::{
	HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{
	FOLDERID_ProgramData, FOLDERID_ProgramFiles, KNOWN_FOLDER_FLAG, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
	SHGetKnownFolderPath, ShellExecuteExW,
};
use windows::core::{Error, HRESULT, PCWSTR, Result, w};

use super::{CLSID_TEXT, ObjectSecurity, err, wide};

const DLL: &str = "moq_studio_vcam.dll";
const HELPER: &str = "moq-studio-vcam-setup.exe";
const SOURCE: PCWSTR = w!("StudioSource");
// Administrators own both objects. The protected DACL grants write only to
// SYSTEM and Administrators, and execute/read to LocalService and users.
const STAGING_ACL: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFX;;;LS)(A;;FRFX;;;BU)";

fn path_wide(path: &Path) -> Vec<u16> {
	path.as_os_str().encode_wide().chain([0]).collect()
}

fn server_key() -> Vec<u16> {
	wide(&format!(r"Software\Classes\CLSID\{CLSID_TEXT}\InprocServer32"))
}

fn registered(root: HKEY, name: PCWSTR) -> Result<Option<PathBuf>> {
	// Windows' maximum extended path includes the terminating NUL.
	let mut path = vec![0u16; 32_768];
	let mut size = (path.len() * 2) as u32;
	let status = unsafe {
		RegGetValueW(
			root,
			PCWSTR(server_key().as_ptr()),
			name,
			RRF_RT_REG_SZ,
			None,
			Some(path.as_mut_ptr().cast()),
			Some(&mut size),
		)
	};
	if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
		return Ok(None);
	}
	status.ok()?;
	let len = path.iter().position(|&c| c == 0).ok_or_else(|| err(E_INVALIDARG))?;
	Ok(Some(OsString::from_wide(&path[..len]).into()))
}

fn register(root: HKEY, path: &Path, source: Option<&Path>) -> Result<()> {
	let key = server_key();
	let set = |name, value: Vec<u16>| unsafe {
		RegSetKeyValueW(
			root,
			PCWSTR(key.as_ptr()),
			name,
			REG_SZ.0,
			Some(value.as_ptr().cast()),
			(value.len() * 2) as u32,
		)
		.ok()
	};
	set(w!("ThreadingModel"), wide("Both"))?;
	if let Some(source) = source {
		set(SOURCE, path_wide(source))?;
	}
	// Publish last. A failed copy or registry update leaves the previous
	// InprocServer32 pointing at a complete image.
	set(PCWSTR::null(), path_wide(path))
}

fn unregister(root: HKEY) -> Result<()> {
	let key = wide(&format!(r"Software\Classes\CLSID\{CLSID_TEXT}"));
	let status = unsafe { RegDeleteTreeW(root, PCWSTR(key.as_ptr())) };
	if !matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
		status.ok()?;
	}
	Ok(())
}

fn directory() -> Result<PathBuf> {
	// One direct child of the system known folder. No environment expansion
	// or user-creatable intermediate directories.
	let root = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KNOWN_FOLDER_FLAG(0), None)? };
	let path = OsString::from_wide(unsafe { root.as_wide() });
	unsafe { CoTaskMemFree(Some(root.0.cast())) };
	Ok(PathBuf::from(path).join("kixel.live Studio Camera"))
}

fn legacy_directory() -> Result<PathBuf> {
	let root = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramData, KNOWN_FOLDER_FLAG(0), None)? };
	let path = OsString::from_wide(unsafe { root.as_wide() });
	unsafe { CoTaskMemFree(Some(root.0.cast())) };
	Ok(PathBuf::from(path).join("kixel.live").join("Studio").join("vcam"))
}

fn staged_name() -> Result<String> {
	Ok(format!(
		"moq_studio_vcam-{:032x}.dll",
		unsafe { CoCreateGuid()? }.to_u128()
	))
}

fn is_staged(path: &Path, dir: &Path) -> bool {
	path.parent() == Some(dir)
		&& path
			.file_name()
			.and_then(|name| name.to_str())
			.and_then(|name| name.strip_prefix("moq_studio_vcam-"))
			.and_then(|name| name.strip_suffix(".dll"))
			.is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn regular(path: &Path, dir: bool) -> io::Result<bool> {
	let meta = fs::symlink_metadata(path)?;
	Ok(
		meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
			&& if dir { meta.is_dir() } else { meta.is_file() },
	)
}

fn protected(path: &Path, security: &ObjectSecurity) -> Result<bool> {
	let mut actual = PSECURITY_DESCRIPTOR::default();
	unsafe {
		GetNamedSecurityInfoW(
			PCWSTR(path_wide(path).as_ptr()),
			SE_FILE_OBJECT,
			OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
			None,
			None,
			None,
			None,
			&mut actual,
		)
		.ok()?;
	}
	let result = matches_security(actual, security.descriptor);
	unsafe {
		let _ = LocalFree(Some(HLOCAL(actual.0)));
	}
	result
}

fn matches_security(actual: PSECURITY_DESCRIPTOR, expected: PSECURITY_DESCRIPTOR) -> Result<bool> {
	let mut control = 0;
	unsafe {
		GetSecurityDescriptorControl(actual, &mut control, &mut 0)?;
	}
	if control & SE_DACL_PROTECTED.0 == 0 {
		return Ok(false);
	}
	let mut owner = Default::default();
	let mut defaulted = Default::default();
	unsafe {
		GetSecurityDescriptorOwner(actual, &mut owner, &mut defaulted)?;
	}
	if owner.0.is_null() || !unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) }.as_bool() {
		return Ok(false);
	}
	let acl = |sd| -> Result<_> {
		let mut present = Default::default();
		let mut acl = std::ptr::null_mut();
		unsafe {
			GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut Default::default())?;
		}
		if !present.as_bool() || acl.is_null() {
			return Err(err(E_ACCESSDENIED));
		}
		// The two descriptors remain live throughout this comparison.
		Ok(unsafe { std::slice::from_raw_parts(acl.cast::<u8>(), (*acl).AclSize.into()) })
	};
	Ok(acl(actual)? == acl(expected)?)
}

fn lock_directory(dir: &Path, security: &ObjectSecurity) -> Result<File> {
	match unsafe { CreateDirectoryW(PCWSTR(path_wide(dir).as_ptr()), Some(security.pointer())) } {
		Err(e) if e.code() == HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) => (),
		result => result?,
	}
	if !regular(dir, true)? || !protected(dir, security)? {
		return Err(err(E_ACCESSDENIED));
	}
	// Exclude simultaneous upgrades/uninstalls from other sessions while
	// switching the registry and pruning previous generations.
	Ok(File::options()
		.write(true)
		.create(true)
		.truncate(false)
		.share_mode(0)
		.custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
		.open(dir.join("registration.lock"))?)
}

fn digest(path: &Path) -> Result<String> {
	let mut file = BufReader::new(File::open(path)?);
	let mut hash = Sha256::new();
	loop {
		let bytes = file.fill_buf()?;
		if bytes.is_empty() {
			break;
		}
		hash.update(bytes);
		let len = bytes.len();
		file.consume(len);
	}
	let mut hex = String::new();
	for byte in hash.finalize() {
		write!(&mut hex, "{byte:02x}").unwrap();
	}
	Ok(hex)
}

fn current(source: &Path, staged: &Path, dir: &Path) -> Result<bool> {
	if !is_staged(staged, dir) || !regular(dir, true).unwrap_or(false) || !regular(staged, false).unwrap_or(false) {
		return Ok(false);
	}
	let security = ObjectSecurity::from_sddl(STAGING_ACL)?;
	Ok(protected(dir, &security)? && protected(staged, &security)? && digest(source)? == digest(staged)?)
}

fn remove_stale(dir: &Path, keep: Option<&Path>) -> Result<()> {
	for entry in fs::read_dir(dir)? {
		let path = entry?.path();
		if Some(path.as_path()) == keep || !is_staged(&path, dir) || !regular(&path, false)? {
			continue;
		}
		if let Err(e) = fs::remove_file(&path) {
			if e.kind() != io::ErrorKind::PermissionDenied && e.raw_os_error() != Some(ERROR_SHARING_VIOLATION.0 as i32)
			{
				return Err(e.into());
			}
			// Frame Server can keep an old image mapped. Unique names are never
			// reused, so deletion at reboot cannot hit a later installation.
			unsafe {
				MoveFileExW(
					PCWSTR(path_wide(&path).as_ptr()),
					PCWSTR::null(),
					MOVEFILE_DELAY_UNTIL_REBOOT,
				)?;
			}
		}
	}
	Ok(())
}

fn remove_legacy_staged_in(dir: &Path) -> Result<()> {
	let Ok(entries) = fs::read_dir(dir) else { return Ok(()) };
	for entry in entries {
		let path = entry?.path();
		let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
			continue;
		};
		if !regular(&path, false).unwrap_or(false)
			|| !name
				.strip_prefix("moq_studio_vcam-")
				.is_some_and(|name| name.ends_with(".dll"))
		{
			continue;
		}
		if let Err(error) = fs::remove_file(&path) {
			if error.kind() != io::ErrorKind::PermissionDenied
				&& error.raw_os_error() != Some(ERROR_SHARING_VIOLATION.0 as i32)
			{
				return Err(error.into());
			}
			unsafe {
				MoveFileExW(
					PCWSTR(path_wide(&path).as_ptr()),
					PCWSTR::null(),
					MOVEFILE_DELAY_UNTIL_REBOOT,
				)?;
			}
		}
	}
	Ok(())
}

fn remove_legacy_staged() -> Result<()> {
	remove_legacy_staged_in(&legacy_directory()?)
}

fn has_file(dir: &Path, predicate: impl Fn(&Path, &str) -> bool) -> bool {
	fs::read_dir(dir).is_ok_and(|entries| {
		entries.filter_map(|entry| entry.ok()).any(|entry| {
			let path = entry.path();
			let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
				return false;
			};
			regular(&path, false).unwrap_or(false) && predicate(&path, name)
		})
	})
}

fn has_staged(dir: &Path) -> bool {
	has_file(dir, |path, _| is_staged(path, dir))
}

fn has_legacy_staged(dir: &Path) -> bool {
	has_file(dir, |_, name| {
		name.strip_prefix("moq_studio_vcam-")
			.is_some_and(|name| name.ends_with(".dll"))
	})
}

fn verify(path: &Path, expected: Option<&str>) -> Result<()> {
	if !regular(path, false)? || expected.ok_or_else(|| err(E_ACCESSDENIED))? != digest(path)? {
		return Err(err(E_ACCESSDENIED));
	}
	Ok(())
}

fn install(source: &Path, expected: Option<&str>) -> Result<()> {
	let security = ObjectSecurity::from_sddl(STAGING_ACL)?;
	let dir = directory()?;
	let _lock = lock_directory(&dir, &security)?;
	stage(&dir, source, &security, |path| {
		if !protected(path, &security)? {
			return Err(err(E_ACCESSDENIED));
		}
		if expected.is_some() {
			verify(path, expected)?;
		}
		register(HKEY_LOCAL_MACHINE, path, Some(source))
	})
}

fn stage(
	dir: &Path,
	source: &Path,
	security: &ObjectSecurity,
	publish: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
	let path = dir.join(staged_name()?);
	let handle = unsafe {
		CreateFileW(
			PCWSTR(path_wide(&path).as_ptr()),
			GENERIC_WRITE.0,
			FILE_SHARE_NONE,
			Some(security.pointer()),
			CREATE_NEW,
			FILE_ATTRIBUTE_NORMAL,
			None,
		)?
	};
	let mut output = unsafe { File::from_raw_handle(handle.0) };
	let result = (|| -> Result<()> {
		let mut input = File::options()
			.read(true)
			.share_mode(FILE_SHARE_READ.0)
			.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
			.open(source)?;
		// Copy only the bytes. CopyFile can propagate the user DLL's ACL.
		io::copy(&mut input, &mut output)?;
		output.sync_all()?;
		Ok(())
	})();
	drop(output);
	if let Err(e) = result.and_then(|_| publish(&path)) {
		fs::remove_file(&path)?;
		return Err(e);
	}
	remove_stale(dir, Some(&path))?;
	remove_legacy_staged()
}

fn uninstall(owner: Option<&Path>) -> Result<()> {
	let dir = directory()?;
	let _lock = lock_directory(&dir, &ObjectSecurity::from_sddl(STAGING_ACL)?)?;
	if let Some(owner) = owner {
		// New registrations record their source so an old install cannot remove
		// a newer one. Legacy registrations had no source value, but their class
		// registration and staged generations still belong to this installer and
		// must be retired during uninstall.
		if let Some(registered_owner) = registered(HKEY_LOCAL_MACHINE, SOURCE)?
			&& registered_owner != owner
		{
			return Ok(());
		}
	}
	unregister(HKEY_LOCAL_MACHINE)?;
	remove_stale(&dir, None)?;
	remove_legacy_staged()
}

fn elevate(action: PCWSTR) -> Result<()> {
	let helper = path_wide(&std::env::current_exe()?.with_file_name(HELPER));
	let mut execute = SHELLEXECUTEINFOW {
		cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
		fMask: SEE_MASK_NOCLOSEPROCESS,
		lpVerb: w!("runas"),
		lpFile: PCWSTR(helper.as_ptr()),
		lpParameters: action,
		..Default::default()
	};
	unsafe {
		ShellExecuteExW(&mut execute)?;
	}
	if execute.hProcess.is_invalid() {
		return Err(err(E_ACCESSDENIED));
	}
	let _process = unsafe { OwnedHandle::from_raw_handle(execute.hProcess.0) };
	if unsafe { WaitForSingleObject(execute.hProcess, INFINITE) } != WAIT_OBJECT_0 {
		return Err(Error::from_thread());
	}
	let mut code = 0;
	unsafe {
		GetExitCodeProcess(execute.hProcess, &mut code)?;
	}
	if code != 0 {
		return Err(err(HRESULT::from_win32(code)));
	}
	Ok(())
}

/// Entry point for the packaged helper. Neither paths nor the expected
/// digest are supplied by the process requesting elevation.
pub fn setup(action: &str, expected: Option<&str>) -> Result<()> {
	let source = std::env::current_exe()?.with_file_name(DLL);
	match action {
		"--verify" => verify(&source, expected),
		"--register" => install(&source, Some(expected.ok_or_else(|| err(E_ACCESSDENIED))?)),
		"--unregister" => uninstall(Some(&source)),
		"--uninstall" => {
			if registered(HKEY_CURRENT_USER, PCWSTR::null())?.as_ref() == Some(&source) {
				unregister(HKEY_CURRENT_USER)?;
			}
			let machine = registered(HKEY_LOCAL_MACHINE, PCWSTR::null())?.is_some();
			let stale = has_staged(&directory()?) || has_legacy_staged(&legacy_directory()?);
			if machine || stale {
				elevate(w!("--unregister"))?;
			}
			Ok(())
		}
		_ => Err(err(E_INVALIDARG)),
	}
}

pub(super) fn activate<T>(create: impl Fn() -> Result<T>) -> Result<T> {
	let source = std::env::current_exe()?.with_file_name(DLL);
	if !regular(&source, false)? {
		return Err(err(E_INVALIDARG));
	}
	if let Some(machine) = registered(HKEY_LOCAL_MACHINE, PCWSTR::null())? {
		// A stale service registration can still activate successfully, so
		// check its actual contents before starting the camera after an update.
		if !current(&source, &machine, &directory()?)? {
			elevate(w!("--register"))?;
		}
		unregister(HKEY_CURRENT_USER)?;
		return create();
	}
	match register(HKEY_CURRENT_USER, &source, None).and_then(|_| create()) {
		Err(e)
			if matches!(
				e.code(),
				E_ACCESSDENIED | REGDB_E_CLASSNOTREG | CO_E_SERVER_EXEC_FAILURE
			) =>
		{
			unregister(HKEY_CURRENT_USER)?;
			elevate(w!("--register"))?;
			create()
		}
		result => result,
	}
}

fn dll_path() -> Result<PathBuf> {
	let mut module = HMODULE::default();
	unsafe {
		GetModuleHandleExW(
			GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
			PCWSTR(DllRegisterServer as *const () as *const u16),
			&mut module,
		)?;
	}
	let mut path = vec![0u16; 32_768];
	let length = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
	if length == 0 || length >= path.len() {
		return Err(Error::from_thread());
	}
	Ok(OsString::from_wide(&path[..length]).into())
}

// Manual COM self-registration is already executing the loaded module. Use
// the same staging rules as the installer, never register its original path.
#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> HRESULT {
	dll_path()
		.and_then(|source| install(&source, None))
		.map_or_else(|e| e.code(), |_| S_OK)
}

#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
	unregister(HKEY_CURRENT_USER)
		.and_then(|_| uninstall(None))
		.map_or_else(|e| e.code(), |_| S_OK)
}

#[cfg(test)]
#[path = "registration/test.rs"]
mod test;
