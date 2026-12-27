//! COM source and DXGI hand-off used by the Windows 11 frame server.

use super::SURFACE_SLOTS;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{
	CloseHandle, E_ACCESSDENIED, E_INVALIDARG, E_NOINTERFACE, E_POINTER, ERROR_PIPE_CONNECTED, GENERIC_ALL,
	GENERIC_READ, HLOCAL, HMODULE, INVALID_HANDLE_VALUE, LocalFree, REGDB_E_CLASSNOTREG, S_OK, WIN32_ERROR,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
	D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
	D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11Device1, ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{
	D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
	D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
	D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
	D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIDevice, IDXGIFactory4};
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
	CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_OUTBOUND,
	ReadFile, WriteFile,
};
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory, IClassFactory_Impl, StructuredStorage::PROPVARIANT};
use windows::Win32::System::LibraryLoader::{
	GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryW,
};
use windows::Win32::System::Memory::{
	CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Pipes::{
	ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, NAMED_PIPE_MODE, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
	PIPE_WAIT,
};
use windows::Win32::System::Registry::{
	HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
	RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetTickCount64};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{
	FOLDERID_ProgramData, KNOWN_FOLDER_FLAG, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath,
	ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCSTR, PCWSTR, PWSTR, Ref, Result, implement};

/// Stable source id passed to `MFCreateVirtualCamera` and registered in COM.
pub const CLSID: GUID = GUID::from_u128(0x6f1b9a7c_ef4c_4db0_8d0e_8c6b9a6a9f27);

/// The names are global so the Frame Server services can open the resources
/// even though they run outside Studio's user session. The source DLL is copied
/// to an ACL-protected ProgramData path before any elevated registration.
const SURFACE_NAME_PREFIX: &str = "Global\\moq-studio-vcam-surface-";
const CONFIG_NAME: &str = "Global\\moq-studio-vcam-config";
const PIPE_NAME: &str = r"\\.\pipe\moq-studio-vcam-config";
const FRIENDLY_NAME: &str = "kixel.live Studio";
const CLSID_TEXT: &str = "{6f1b9a7c-ef4c-4db0-8d0e-8c6b9a6a9f27}";

const HNS_PER_SECOND: i64 = 10_000_000;
const CONFIG_SIZE: usize = 20;
static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);

struct Live;

impl Live {
	fn new() -> Self {
		LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
		Self
	}
}

impl Drop for Live {
	fn drop(&mut self) {
		LIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
	}
}

fn wide(value: &str) -> Vec<u16> {
	value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn err(code: HRESULT) -> windows::core::Error {
	windows::core::Error::from(code)
}

/// Security for the cross-session objects. Frame Server runs as LocalService,
/// while Studio runs as the interactive user. The descriptor grants only
/// those principals and SYSTEM access to this session's hand-off objects.
struct ObjectSecurity {
	descriptor: PSECURITY_DESCRIPTOR,
	attributes: SECURITY_ATTRIBUTES,
}

impl ObjectSecurity {
	fn new() -> Result<Self> {
		let descriptor_text = wide("D:(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;IU)");
		let mut descriptor = PSECURITY_DESCRIPTOR::default();
		unsafe {
			ConvertStringSecurityDescriptorToSecurityDescriptorW(
				PCWSTR(descriptor_text.as_ptr()),
				1,
				&mut descriptor,
				None,
			)?;
		}
		let attributes = SECURITY_ATTRIBUTES {
			nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
			lpSecurityDescriptor: descriptor.0,
			bInheritHandle: BOOL(0),
		};
		Ok(Self { descriptor, attributes })
	}

	fn pointer(&self) -> *const SECURITY_ATTRIBUTES {
		&self.attributes
	}
}

impl Drop for ObjectSecurity {
	fn drop(&mut self) {
		unsafe {
			let _ = LocalFree(Some(HLOCAL(self.descriptor.0)));
		}
	}
}

#[path = "channel.rs"]
mod channel;
pub use channel::Channel;

fn surface_name(slot: usize) -> String {
	format!("{SURFACE_NAME_PREFIX}{slot}")
}

#[derive(Clone, Copy)]
struct Config {
	width: u32,
	height: u32,
	framerate: u32,
	adapter_luid: u64,
}

/// Publish the current canvas before activating the source DLL.
pub struct ConfigMapping {
	mapping: Option<windows::Win32::Foundation::HANDLE>,
	_pipe: ConfigPipe,
}

pub struct ConfigPipe {
	handle: windows::Win32::Foundation::HANDLE,
	stop: Arc<AtomicBool>,
	thread: Option<std::thread::JoinHandle<()>>,
}

unsafe impl Send for ConfigMapping {}
unsafe impl Send for ConfigPipe {}

fn config_pipe(width: u32, height: u32, framerate: u32, adapter_luid: u64) -> Result<ConfigPipe> {
	let security = ObjectSecurity::new()?;
	let name = wide(PIPE_NAME);
	let pipe = unsafe {
		CreateNamedPipeW(
			PCWSTR(name.as_ptr()),
			PIPE_ACCESS_OUTBOUND,
			NAMED_PIPE_MODE(PIPE_TYPE_BYTE.0 | PIPE_READMODE_BYTE.0 | PIPE_WAIT.0),
			1,
			CONFIG_SIZE as u32,
			CONFIG_SIZE as u32,
			0,
			Some(security.pointer()),
		)
	};
	if pipe.is_invalid() {
		return Err(windows::core::Error::from_thread());
	}
	let mut bytes = Vec::with_capacity(CONFIG_SIZE);
	bytes.extend(width.to_ne_bytes());
	bytes.extend(height.to_ne_bytes());
	bytes.extend(framerate.to_ne_bytes());
	bytes.extend(adapter_luid.to_ne_bytes());
	let handle = pipe.0 as usize;
	let stop = Arc::new(AtomicBool::new(false));
	let thread_stop = stop.clone();
	let thread = std::thread::spawn(move || {
		let pipe = windows::Win32::Foundation::HANDLE(handle as *mut c_void);
		while !thread_stop.load(Ordering::Acquire) {
			let connected = match unsafe { ConnectNamedPipe(pipe, None) } {
				Ok(()) => true,
				Err(error) if error.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => true,
				Err(_) => false,
			};
			if !connected {
				break;
			}
			unsafe {
				let _ = WriteFile(pipe, Some(&bytes), None, None);
				let _ = FlushFileBuffers(pipe);
				let _ = DisconnectNamedPipe(pipe);
			}
		}
	});
	Ok(ConfigPipe {
		handle: pipe,
		stop,
		thread: Some(thread),
	})
}

impl Drop for ConfigPipe {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Release);
		// Connect a local reader to wake a synchronous ConnectNamedPipe call. The
		// server writes one final config, then observes stop before reconnecting.
		let name = wide(PIPE_NAME);
		if let Ok(client) = unsafe {
			CreateFileW(
				PCWSTR(name.as_ptr()),
				GENERIC_READ.0,
				FILE_SHARE_READ,
				None,
				OPEN_EXISTING,
				FILE_ATTRIBUTE_NORMAL,
				Default::default(),
			)
		} {
			let mut bytes = [0u8; CONFIG_SIZE];
			let _ = unsafe { ReadFile(client, Some(&mut bytes), None, None) };
			let _ = unsafe { CloseHandle(client) };
		}
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
		let _ = unsafe { CloseHandle(self.handle) };
	}
}

impl Drop for ConfigMapping {
	fn drop(&mut self) {
		if let Some(mapping) = self.mapping.take() {
			let _ = unsafe { CloseHandle(mapping) };
		}
	}
}

pub fn write_config(width: u32, height: u32, framerate: u32, adapter_luid: u64) -> Result<ConfigMapping> {
	if width == 0 || height == 0 || framerate == 0 {
		return Err(err(E_INVALIDARG));
	}
	let pipe = config_pipe(width, height, framerate, adapter_luid)?;
	let name = wide(CONFIG_NAME);
	let security = ObjectSecurity::new()?;
	let mapping = match unsafe {
		CreateFileMappingW(
			INVALID_HANDLE_VALUE,
			Some(security.pointer()),
			PAGE_READWRITE,
			0,
			CONFIG_SIZE as u32,
			PCWSTR(name.as_ptr()),
		)
	} {
		Ok(mapping) => mapping,
		Err(error) => {
			tracing::warn!(
				?error,
				"global camera configuration mapping is unavailable, using the named-pipe fallback"
			);
			return Ok(ConfigMapping {
				mapping: None,
				_pipe: pipe,
			});
		}
	};
	let view = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, CONFIG_SIZE) };
	if view.Value.is_null() {
		tracing::warn!("global camera configuration mapping is unavailable, using the named-pipe fallback");
		let _ = unsafe { CloseHandle(mapping) };
		return Ok(ConfigMapping {
			mapping: None,
			_pipe: pipe,
		});
	}
	unsafe {
		std::ptr::write_unaligned(view.Value.cast::<u32>(), width);
		std::ptr::write_unaligned(view.Value.cast::<u32>().add(1), height);
		std::ptr::write_unaligned(view.Value.cast::<u32>().add(2), framerate);
		std::ptr::write_unaligned(view.Value.cast::<u8>().add(12).cast::<u64>(), adapter_luid);
		if let Err(error) = UnmapViewOfFile(view) {
			let _ = CloseHandle(mapping);
			return Err(error);
		}
	}
	Ok(ConfigMapping {
		mapping: Some(mapping),
		_pipe: pipe,
	})
}

fn config_from_bytes(bytes: [u8; CONFIG_SIZE]) -> Option<Config> {
	let config = Config {
		width: u32::from_ne_bytes(bytes[0..4].try_into().ok()?),
		height: u32::from_ne_bytes(bytes[4..8].try_into().ok()?),
		framerate: u32::from_ne_bytes(bytes[8..12].try_into().ok()?),
		adapter_luid: u64::from_ne_bytes(bytes[12..20].try_into().ok()?),
	};
	(config.width != 0 && config.height != 0 && config.framerate != 0).then_some(config)
}

fn read_pipe_config() -> Option<Config> {
	let name = wide(PIPE_NAME);
	let pipe = unsafe {
		CreateFileW(
			PCWSTR(name.as_ptr()),
			GENERIC_READ.0,
			FILE_SHARE_READ,
			None,
			OPEN_EXISTING,
			FILE_ATTRIBUTE_NORMAL,
			Default::default(),
		)
		.ok()?
	};
	let mut bytes = [0u8; CONFIG_SIZE];
	let mut offset = 0;
	let result = loop {
		let mut read = 0;
		let result = unsafe { ReadFile(pipe, Some(&mut bytes[offset..]), Some(&mut read), None) };
		if result.is_err() || read == 0 {
			break result;
		}
		offset += read as usize;
		if offset == CONFIG_SIZE {
			break Ok(());
		}
	};
	let _ = unsafe { CloseHandle(pipe) };
	result.ok().and_then(|_| config_from_bytes(bytes))
}

fn read_config() -> Config {
	if let Some(config) = read_pipe_config() {
		return config;
	}
	let name = wide(CONFIG_NAME);
	let Ok(mapping) = (unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) }) else {
		return Config {
			width: 1280,
			height: 720,
			framerate: 30,
			adapter_luid: 0,
		};
	};
	let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, CONFIG_SIZE) };
	let config = if view.Value.is_null() {
		None
	} else {
		unsafe {
			let bytes: Option<&[u8; CONFIG_SIZE]> = std::slice::from_raw_parts(view.Value.cast::<u8>(), CONFIG_SIZE)
				.try_into()
				.ok();
			bytes.copied().and_then(config_from_bytes)
		}
	};
	unsafe {
		if !view.Value.is_null() {
			let _ = UnmapViewOfFile(view);
		}
		let _ = CloseHandle(mapping);
	}
	config.unwrap_or(Config {
		width: 1280,
		height: 720,
		framerate: 30,
		adapter_luid: 0,
	})
}

fn dll_path() -> Result<Vec<u16>> {
	let mut module = HMODULE::default();
	unsafe {
		GetModuleHandleExW(
			GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
			PCWSTR(DllGetClassObject as *const () as *const u16),
			&mut module,
		)?;
	}
	let mut path = vec![0u16; 32_768];
	let length = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
	if length == 0 || length >= path.len() {
		return Err(windows::core::Error::from_thread());
	}
	path.truncate(length + 1);
	Ok(path)
}

fn registry_path() -> Vec<u16> {
	wide(format!("Software\\Classes\\CLSID\\{}\\InprocServer32", CLSID_TEXT).as_str())
}

fn registry_error(code: WIN32_ERROR) -> windows::core::Error {
	windows::core::Error::from_hresult(HRESULT::from_win32(code.0))
}

unsafe fn register_com(root: HKEY, path: &[u16]) -> Result<()> {
	let key_path = registry_path();
	let mut key = HKEY::default();
	let status = unsafe {
		RegCreateKeyExW(
			root,
			PCWSTR(key_path.as_ptr()),
			None,
			PCWSTR::null(),
			REG_OPTION_NON_VOLATILE,
			KEY_WRITE,
			None,
			&mut key,
			None,
		)
	};
	if status != WIN32_ERROR(0) {
		return Err(registry_error(status));
	}
	let result = (|| {
		let bytes = unsafe { std::slice::from_raw_parts(path.as_ptr().cast::<u8>(), path.len() * 2) };
		let status = unsafe { RegSetValueExW(key, PCWSTR::null(), None, REG_SZ, Some(bytes)) };
		if status != WIN32_ERROR(0) {
			return Err(registry_error(status));
		}
		let threading = wide("Both");
		let bytes = unsafe { std::slice::from_raw_parts(threading.as_ptr().cast::<u8>(), threading.len() * 2) };
		let status = unsafe { RegSetValueExW(key, PCWSTR(wide("ThreadingModel").as_ptr()), None, REG_SZ, Some(bytes)) };
		if status != WIN32_ERROR(0) {
			return Err(registry_error(status));
		}
		Ok(())
	})();
	let _ = unsafe { RegCloseKey(key) };
	result
}

unsafe fn unregister_com(root: HKEY) -> Result<()> {
	let key_path = wide(format!("Software\\Classes\\CLSID\\{}", CLSID_TEXT).as_str());
	let status = unsafe { RegDeleteTreeW(root, PCWSTR(key_path.as_ptr())) };
	if status != WIN32_ERROR(0) && status != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
		return Err(registry_error(status));
	}
	Ok(())
}

fn register_user(path: &[u16]) -> Result<()> {
	unsafe { register_com(HKEY_CURRENT_USER, path) }
}

fn register_machine(path: &[u16]) -> Result<()> {
	unsafe { register_com(HKEY_LOCAL_MACHINE, path) }
}

fn system_executable(name: &str) -> Result<Vec<u16>> {
	let mut module = vec![0u16; 32_768];
	let length = unsafe { GetSystemDirectoryW(Some(&mut module)) } as usize;
	if length == 0 || length + name.encode_utf16().count() + 2 >= module.len() {
		return Err(windows::core::Error::from_thread());
	}
	module.truncate(length);
	module.push('\\' as u16);
	module.extend(name.encode_utf16());
	module.push(0);
	Ok(module)
}

fn known_folder(folder: &GUID) -> Result<String> {
	let path = unsafe { SHGetKnownFolderPath(folder, KNOWN_FOLDER_FLAG(0), None)? };
	let mut length = 0;
	unsafe {
		while *path.0.add(length) != 0 {
			length += 1;
		}
	}
	let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path.0, length) });
	unsafe { CoTaskMemFree(Some(path.0.cast())) };
	Ok(value)
}

fn elevate_registration(path: &[u16]) -> Result<()> {
	// Never let an elevated process load the user-writable DLL. The trusted
	// cmd.exe first copies it to an ACL-protected, unique ProgramData path, then
	// reg.exe writes the COM registration without loading the DLL. A new name
	// also lets updates proceed while Frame Server still has an older image.
	let source = String::from_utf16_lossy(&path[..path.len().saturating_sub(1)]);
	let directory = format!(r"{}\kixel.live\Studio\vcam", known_folder(&FOLDERID_ProgramData)?);
	let destination = format!(r"{}\moq_studio_vcam-{}.dll", directory, unsafe { GetTickCount64() });
	let reg = system_executable("reg.exe")?;
	let reg = String::from_utf16_lossy(&reg[..reg.len().saturating_sub(1)]);
	let icacls = system_executable("icacls.exe")?;
	let icacls = String::from_utf16_lossy(&icacls[..icacls.len().saturating_sub(1)]);
	if [
		source.as_str(),
		directory.as_str(),
		destination.as_str(),
		reg.as_str(),
		icacls.as_str(),
	]
	.iter()
	.any(|value| {
		value
			.chars()
			.any(|character| matches!(character, '"' | '&' | '|' | '<' | '>' | '%'))
	}) {
		return Err(err(E_INVALIDARG));
	}
	let command = format!(
		"/D /S /C \"(if not exist \"{}\" mkdir \"{}\") && \"{}\" \"{}\" /inheritance:r /grant:r \"*S-1-5-18:(OI)(CI)(F)\" \"*S-1-5-32-544:(OI)(CI)(F)\" \"*S-1-5-19:(OI)(CI)(RX)\" >NUL && del /f /q \"{}\\moq_studio_vcam-*.dll\" >NUL 2>NUL && copy /Y \"{}\" \"{}\" >NUL && \"{}\" ADD \"HKLM\\Software\\Classes\\CLSID\\{}\\InprocServer32\" /ve /t REG_SZ /d \"{}\" /f && \"{}\" ADD \"HKLM\\Software\\Classes\\CLSID\\{}\\InprocServer32\" /v ThreadingModel /t REG_SZ /d Both /f\"",
		directory,
		directory,
		icacls,
		directory,
		directory,
		source,
		destination,
		reg,
		CLSID_TEXT,
		destination,
		reg,
		CLSID_TEXT,
	);
	let module = system_executable("cmd.exe")?;
	let verb = wide("runas");
	let mut args = wide(&command);
	let mut execute = SHELLEXECUTEINFOW {
		cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
		fMask: SEE_MASK_NOCLOSEPROCESS,
		lpVerb: PCWSTR(verb.as_ptr()),
		lpFile: PCWSTR(module.as_ptr()),
		lpParameters: PCWSTR(args.as_mut_ptr()),
		nShow: SW_HIDE.0,
		..Default::default()
	};
	unsafe {
		ShellExecuteExW(&mut execute)?;
	}
	if execute.hProcess.is_invalid() {
		return Err(windows::core::Error::from_hresult(E_ACCESSDENIED));
	}
	unsafe {
		windows::Win32::System::Threading::WaitForSingleObject(
			execute.hProcess,
			windows::Win32::System::Threading::INFINITE,
		);
		let mut code = 1;
		windows::Win32::System::Threading::GetExitCodeProcess(execute.hProcess, &mut code)?;
		CloseHandle(execute.hProcess)?;
		if code != 0 {
			return Err(err(HRESULT::from_win32(code)));
		}
	}
	Ok(())
}

/// Register and start the session-lifetime camera. HKCU is attempted before
/// asking for elevation, so a per-user installation normally needs no UAC.
pub struct Camera {
	inner: IMFVirtualCamera,
	id: String,
}

// IMFVirtualCamera is created and released on the vcam worker thread. The
// wrapper is moved into that thread before any method is called.
unsafe impl Send for Camera {}

type CreateVirtualCameraFn = unsafe extern "system" fn(
	MFVirtualCameraType,
	MFVirtualCameraLifetime,
	MFVirtualCameraAccess,
	PCWSTR,
	PCWSTR,
	*const GUID,
	u32,
	*mut *mut c_void,
) -> HRESULT;

/// Resolve the Windows 11-only entry point without making it a load-time
/// dependency. Studio still starts on Windows 10, where the camera is simply
/// unavailable.
unsafe fn create_virtual_camera(
	type_: MFVirtualCameraType,
	lifetime: MFVirtualCameraLifetime,
	access: MFVirtualCameraAccess,
	friendly: PCWSTR,
	source: PCWSTR,
) -> Result<IMFVirtualCamera> {
	let module = unsafe { LoadLibraryW(PCWSTR(wide("mfsensorgroup.dll").as_ptr()))? };
	let Some(address) = (unsafe { GetProcAddress(module, PCSTR(c"MFCreateVirtualCamera".as_ptr() as *const u8)) })
	else {
		return Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_PROC_NOT_FOUND.0,
		)));
	};
	let function: CreateVirtualCameraFn = unsafe { std::mem::transmute(address) };
	let mut raw = std::ptr::null_mut();
	unsafe {
		function(type_, lifetime, access, friendly, source, std::ptr::null(), 0, &mut raw).ok()?;
		Ok(IMFVirtualCamera::from_raw(raw))
	}
}

fn symbolic_link(camera: &IMFVirtualCamera) -> String {
	let fallback = format!("mf:{}", CLSID_TEXT);
	let Ok(source) = (unsafe { camera.GetMediaSource() }) else {
		return fallback;
	};
	let Ok(source) = source.cast::<IMFMediaSourceEx>() else {
		return fallback;
	};
	let Ok(attributes) = (unsafe { source.GetSourceAttributes() }) else {
		return fallback;
	};
	let mut value = PWSTR::null();
	let mut length = 0;
	if unsafe {
		attributes.GetAllocatedString(
			&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
			&mut value,
			&mut length,
		)
	}
	.is_err()
	{
		return fallback;
	}
	let link = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(value.0, length as usize)) };
	unsafe { CoTaskMemFree(Some(value.0.cast())) };
	if link.is_empty() { fallback } else { link }
}

pub fn open_camera(path: &[u16]) -> Result<Camera> {
	unsafe {
		MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
	}
	let path = path.to_vec();
	if let Err(error) = register_user(&path) {
		tracing::warn!(?error, "per-user virtual-camera registration failed");
	}
	let create = || -> Result<Camera> {
		let name = wide(FRIENDLY_NAME);
		let source = wide(CLSID_TEXT);
		unsafe {
			let camera = create_virtual_camera(
				MFVirtualCameraType_SoftwareCameraSource,
				MFVirtualCameraLifetime_Session,
				MFVirtualCameraAccess_CurrentUser,
				PCWSTR(name.as_ptr()),
				PCWSTR(source.as_ptr()),
			)?;
			camera.Start(None)?;
			let id = symbolic_link(&camera);
			Ok(Camera { inner: camera, id })
		}
	};
	let result = match create() {
		Ok(camera) => Ok(camera),
		Err(error)
			if matches!(
				error.code(),
				E_ACCESSDENIED | REGDB_E_CLASSNOTREG | windows::Win32::Foundation::CO_E_SERVER_EXEC_FAILURE
			) =>
		{
			let _ = unsafe { unregister_com(HKEY_CURRENT_USER) };
			match elevate_registration(&path) {
				Ok(()) => create(),
				Err(error) => Err(error),
			}
		}
		Err(error) => Err(error),
	};
	if result.is_err() {
		unsafe {
			let _ = MFShutdown();
		}
	}
	result
}

impl Camera {
	pub fn id(&self) -> &str {
		&self.id
	}
}

impl Drop for Camera {
	fn drop(&mut self) {
		unsafe {
			let _ = self.inner.Remove();
			let _ = MFShutdown();
		}
	}
}

/// COM's frame-source factory. It is intentionally tiny. The source object is
/// created for each activation, while the named DXGI surface is shared with
/// Studio's process.
#[implement(IMFActivate)]
struct Activator {
	attributes: IMFAttributes,
	source: IMFMediaSourceEx,
	_live: Live,
}

impl Activator {
	fn new() -> Result<Self> {
		let mut attributes = None;
		unsafe {
			MFCreateAttributes(&mut attributes, 8)?;
		}
		let attributes = attributes.ok_or_else(|| err(E_NOINTERFACE))?;
		unsafe {
			attributes.SetUINT32(&MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES, 1)?;
			attributes.SetGUID(&MFT_TRANSFORM_CLSID_Attribute, &CLSID)?;
		}
		let state = Arc::new(SourceState::new(attributes.clone())?);
		let source = make_source(state)?;
		Ok(Self {
			attributes,
			source,
			_live: Live::new(),
		})
	}
}

impl IMFAttributes_Impl for Activator_Impl {
	fn GetItem(&self, key: *const GUID, value: *mut PROPVARIANT) -> Result<()> {
		unsafe { self.attributes.GetItem(key, Some(value)) }
	}
	fn GetItemType(&self, key: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
		unsafe { self.attributes.GetItemType(key) }
	}
	fn CompareItem(&self, key: *const GUID, value: *const PROPVARIANT) -> Result<BOOL> {
		unsafe { self.attributes.CompareItem(key, value) }
	}
	fn Compare(&self, other: Ref<IMFAttributes>, kind: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
		unsafe { self.attributes.Compare(other.unwrap(), kind) }
	}
	fn GetUINT32(&self, key: *const GUID) -> Result<u32> {
		unsafe { self.attributes.GetUINT32(key) }
	}
	fn GetUINT64(&self, key: *const GUID) -> Result<u64> {
		unsafe { self.attributes.GetUINT64(key) }
	}
	fn GetDouble(&self, key: *const GUID) -> Result<f64> {
		unsafe { self.attributes.GetDouble(key) }
	}
	fn GetGUID(&self, key: *const GUID) -> Result<GUID> {
		unsafe { self.attributes.GetGUID(key) }
	}
	fn GetStringLength(&self, key: *const GUID) -> Result<u32> {
		unsafe { self.attributes.GetStringLength(key) }
	}
	fn GetString(&self, key: *const GUID, value: PWSTR, size: u32, length: *mut u32) -> Result<()> {
		let buffer = unsafe { std::slice::from_raw_parts_mut(value.0, size as usize) };
		unsafe { self.attributes.GetString(key, buffer, Some(length)) }
	}
	fn GetAllocatedString(&self, key: *const GUID, value: *mut PWSTR, length: *mut u32) -> Result<()> {
		unsafe { self.attributes.GetAllocatedString(key, value, length) }
	}
	fn GetBlobSize(&self, key: *const GUID) -> Result<u32> {
		unsafe { self.attributes.GetBlobSize(key) }
	}
	fn GetBlob(&self, key: *const GUID, value: *mut u8, size: u32, length: *mut u32) -> Result<()> {
		let buffer = unsafe { std::slice::from_raw_parts_mut(value, size as usize) };
		unsafe { self.attributes.GetBlob(key, buffer, Some(length)) }
	}
	fn GetAllocatedBlob(&self, key: *const GUID, value: *mut *mut u8, size: *mut u32) -> Result<()> {
		unsafe { self.attributes.GetAllocatedBlob(key, value, size) }
	}
	fn GetUnknown(&self, key: *const GUID, riid: *const GUID, value: *mut *mut c_void) -> Result<()> {
		let unknown: IUnknown = unsafe { self.attributes.GetUnknown(key)? };
		unsafe { unknown.query(riid, value).ok() }
	}
	fn SetItem(&self, key: *const GUID, value: *const PROPVARIANT) -> Result<()> {
		unsafe { self.attributes.SetItem(key, value) }
	}
	fn DeleteItem(&self, key: *const GUID) -> Result<()> {
		unsafe { self.attributes.DeleteItem(key) }
	}
	fn DeleteAllItems(&self) -> Result<()> {
		unsafe { self.attributes.DeleteAllItems() }
	}
	fn SetUINT32(&self, key: *const GUID, value: u32) -> Result<()> {
		unsafe { self.attributes.SetUINT32(key, value) }
	}
	fn SetUINT64(&self, key: *const GUID, value: u64) -> Result<()> {
		unsafe { self.attributes.SetUINT64(key, value) }
	}
	fn SetDouble(&self, key: *const GUID, value: f64) -> Result<()> {
		unsafe { self.attributes.SetDouble(key, value) }
	}
	fn SetGUID(&self, key: *const GUID, value: *const GUID) -> Result<()> {
		unsafe { self.attributes.SetGUID(key, value) }
	}
	fn SetString(&self, key: *const GUID, value: &PCWSTR) -> Result<()> {
		unsafe { self.attributes.SetString(key, *value) }
	}
	fn SetBlob(&self, key: *const GUID, value: *const u8, size: u32) -> Result<()> {
		let buffer = unsafe { std::slice::from_raw_parts(value, size as usize) };
		unsafe { self.attributes.SetBlob(key, buffer) }
	}
	fn SetUnknown(&self, key: *const GUID, value: Ref<IUnknown>) -> Result<()> {
		unsafe { self.attributes.SetUnknown(key, value.unwrap()) }
	}
	fn LockStore(&self) -> Result<()> {
		unsafe { self.attributes.LockStore() }
	}
	fn UnlockStore(&self) -> Result<()> {
		unsafe { self.attributes.UnlockStore() }
	}
	fn GetCount(&self) -> Result<u32> {
		unsafe { self.attributes.GetCount() }
	}
	fn GetItemByIndex(&self, index: u32, key: *mut GUID, value: *mut PROPVARIANT) -> Result<()> {
		unsafe { self.attributes.GetItemByIndex(index, key, Some(value)) }
	}
	fn CopyAllItems(&self, destination: Ref<IMFAttributes>) -> Result<()> {
		unsafe { self.attributes.CopyAllItems(destination.unwrap()) }
	}
}

impl IMFActivate_Impl for Activator_Impl {
	fn ActivateObject(&self, riid: *const GUID, value: *mut *mut c_void) -> Result<()> {
		if value.is_null() {
			return Err(err(E_POINTER));
		}
		unsafe { self.source.query(riid, value).ok() }
	}
	fn ShutdownObject(&self) -> Result<()> {
		Ok(())
	}
	fn DetachObject(&self) -> Result<()> {
		Ok(())
	}
}

struct SourceState {
	attributes: IMFAttributes,
	descriptor: IMFPresentationDescriptor,
	queue: IMFMediaEventQueue,
	stream_queue: IMFMediaEventQueue,
	manager: Mutex<Option<IMFDXGIDeviceManager>>,
	slots: [Channel; SURFACE_SLOTS],
	duration: i64,
	adapter_luid: u64,
	next_slot: AtomicUsize,
}

// Media Foundation invokes the source from Frame Server threads. The Windows
// COM interfaces are agile for this source's Both-threaded registration, while
// Rust cannot infer that from their raw interface pointers.
unsafe impl Send for SourceState {}
unsafe impl Sync for SourceState {}

impl SourceState {
	fn new(attributes: IMFAttributes) -> Result<Self> {
		let queue = unsafe { MFCreateEventQueue()? };
		let stream_queue = unsafe { MFCreateEventQueue()? };
		let media_type = unsafe { MFCreateMediaType()? };
		let config = read_config();
		let framerate = config.framerate.max(1);
		unsafe {
			media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
			media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
			media_type.SetUINT64(
				&MF_MT_FRAME_SIZE,
				(u64::from(config.width) << 32) | u64::from(config.height),
			)?;
			media_type.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(framerate) << 32) | 1)?;
			media_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, config.width * 4)?;
			media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
			media_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
		}
		let descriptor = unsafe { MFCreateStreamDescriptor(0, &[Some(media_type.clone())])? };
		let handler = unsafe { descriptor.GetMediaTypeHandler()? };
		unsafe {
			handler.SetCurrentMediaType(&media_type)?;
		}
		unsafe {
			descriptor.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
			descriptor.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
			descriptor.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
			descriptor.SetUINT32(
				&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
				MFFrameSourceTypes_Color.0 as u32,
			)?;
		}
		let presentation = unsafe { MFCreatePresentationDescriptor(Some(&[Some(descriptor)]))? };
		unsafe {
			presentation.SelectStream(0)?;
		}
		Ok(Self {
			attributes,
			descriptor: presentation,
			queue,
			stream_queue,
			manager: Mutex::new(None),
			slots: Channel::pair()?,
			duration: HNS_PER_SECOND / i64::from(framerate),
			adapter_luid: config.adapter_luid,
			next_slot: AtomicUsize::new(0),
		})
	}
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
struct MediaSource {
	state: Arc<SourceState>,
	stream: Arc<StreamSlot>,
	owner: Arc<SourceOwner>,
	_live: Live,
}

struct StreamSlot(Mutex<Option<IMFMediaStream>>);
struct SourceOwner(Mutex<usize>);

unsafe impl Send for StreamSlot {}
unsafe impl Sync for StreamSlot {}
unsafe impl Send for SourceOwner {}
unsafe impl Sync for SourceOwner {}

fn make_source(state: Arc<SourceState>) -> Result<IMFMediaSourceEx> {
	let stream_slot = Arc::new(StreamSlot(Mutex::new(None)));
	let owner = Arc::new(SourceOwner(Mutex::new(0)));
	let source: IMFMediaSourceEx = MediaSource {
		state: state.clone(),
		stream: stream_slot.clone(),
		owner: owner.clone(),
		_live: Live::new(),
	}
	.into();
	*owner.0.lock().unwrap() = source.as_raw() as usize;
	let stream: IMFMediaStream = MediaStream {
		state,
		owner: Arc::downgrade(&owner),
		_live: Live::new(),
	}
	.into();
	*stream_slot.0.lock().unwrap() = Some(stream);
	Ok(source)
}

impl Drop for MediaSource {
	fn drop(&mut self) {
		*self.owner.0.lock().unwrap() = 0;
	}
}

impl IMFMediaEventGenerator_Impl for MediaSource_Impl {
	fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
		unsafe { self.state.queue.GetEvent(flags.0) }
	}
	fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
		unsafe { self.state.queue.BeginGetEvent(callback.as_ref(), state.as_ref()) }
	}
	fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
		unsafe { self.state.queue.EndGetEvent(result.as_ref().unwrap()) }
	}
	fn QueueEvent(&self, met: u32, guid: *const GUID, status: HRESULT, value: *const PROPVARIANT) -> Result<()> {
		unsafe { self.state.queue.QueueEventParamVar(met, guid, status, value) }
	}
}

impl IMFMediaSource_Impl for MediaSource_Impl {
	fn GetCharacteristics(&self) -> Result<u32> {
		Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
	}
	fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
		unsafe { self.state.descriptor.Clone() }
	}
	fn Start(
		&self,
		_descriptor: Ref<IMFPresentationDescriptor>,
		_time_format: *const GUID,
		_position: *const PROPVARIANT,
	) -> Result<()> {
		let stream = self
			.stream
			.0
			.lock()
			.unwrap()
			.clone()
			.ok_or_else(|| err(E_NOINTERFACE))?;
		unsafe {
			self.state
				.queue
				.QueueEventParamUnk(MENewStream.0 as u32, &GUID::zeroed(), S_OK, &stream)?;
			self.state.stream_queue.QueueEventParamVar(
				MEStreamStarted.0 as u32,
				&GUID::zeroed(),
				S_OK,
				std::ptr::null(),
			)?;
			self.state
				.queue
				.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())
		}
	}
	fn Stop(&self) -> Result<()> {
		unsafe {
			self.state.stream_queue.QueueEventParamVar(
				MEStreamStopped.0 as u32,
				&GUID::zeroed(),
				S_OK,
				std::ptr::null(),
			)?;
			self.state
				.queue
				.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())
		}
	}
	fn Pause(&self) -> Result<()> {
		Err(err(MF_E_INVALID_STATE_TRANSITION))
	}
	fn Shutdown(&self) -> Result<()> {
		unsafe {
			self.state.queue.Shutdown()?;
			self.state.stream_queue.Shutdown()?;
		}
		Ok(())
	}
}

impl IMFMediaSourceEx_Impl for MediaSource_Impl {
	fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
		Ok(self.state.attributes.clone())
	}
	fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
		if id != 0 {
			return Err(err(E_INVALIDARG));
		}
		let mut selected = BOOL(0);
		let mut descriptor = None;
		unsafe {
			self.state
				.descriptor
				.GetStreamDescriptorByIndex(0, &mut selected, &mut descriptor)?;
		}
		descriptor.ok_or_else(|| err(E_NOINTERFACE))?.cast()
	}
	fn SetD3DManager(&self, manager: Ref<IUnknown>) -> Result<()> {
		if manager.is_null() {
			*self.state.manager.lock().unwrap() = None;
			return Ok(());
		}
		*self.state.manager.lock().unwrap() = Some(manager.unwrap().cast()?);
		Ok(())
	}
}

impl IMFGetService_Impl for MediaSource_Impl {
	fn GetService(&self, _service: *const GUID, _riid: *const GUID, value: *mut *mut c_void) -> Result<()> {
		if value.is_null() {
			return Err(err(E_POINTER));
		}
		Err(err(MF_E_UNSUPPORTED_SERVICE))
	}
}

impl IKsControl_Impl for MediaSource_Impl {
	fn KsProperty(
		&self,
		_property: *const KSIDENTIFIER,
		_property_length: u32,
		_property_data: *mut c_void,
		_data_length: u32,
		_bytes_returned: *mut u32,
	) -> Result<()> {
		Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_SET_NOT_FOUND.0,
		)))
	}
	fn KsMethod(
		&self,
		_method: *const KSIDENTIFIER,
		_method_length: u32,
		_method_data: *mut c_void,
		_data_length: u32,
		_bytes_returned: *mut u32,
	) -> Result<()> {
		Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_SET_NOT_FOUND.0,
		)))
	}
	fn KsEvent(
		&self,
		_event: *const KSIDENTIFIER,
		_event_length: u32,
		_event_data: *mut c_void,
		_data_length: u32,
		_bytes_returned: *mut u32,
	) -> Result<()> {
		Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_SET_NOT_FOUND.0,
		)))
	}
}

#[implement(IMFMediaStream, IKsControl)]
struct MediaStream {
	state: Arc<SourceState>,
	owner: std::sync::Weak<SourceOwner>,
	_live: Live,
}

impl IMFMediaEventGenerator_Impl for MediaStream_Impl {
	fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
		unsafe { self.state.stream_queue.GetEvent(flags.0) }
	}
	fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
		unsafe { self.state.stream_queue.BeginGetEvent(callback.as_ref(), state.as_ref()) }
	}
	fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
		unsafe { self.state.stream_queue.EndGetEvent(result.as_ref().unwrap()) }
	}
	fn QueueEvent(&self, met: u32, guid: *const GUID, status: HRESULT, value: *const PROPVARIANT) -> Result<()> {
		unsafe { self.state.stream_queue.QueueEventParamVar(met, guid, status, value) }
	}
}

impl IMFMediaStream_Impl for MediaStream_Impl {
	fn GetMediaSource(&self) -> Result<IMFMediaSource> {
		let owner = self.owner.upgrade().ok_or_else(|| err(MF_E_SHUTDOWN))?;
		let raw = *owner.0.lock().unwrap();
		let raw = (raw as *mut c_void).cast();
		let source = unsafe { IMFMediaSourceEx::from_raw_borrowed(&raw) }.ok_or_else(|| err(MF_E_SHUTDOWN))?;
		source.cast()
	}
	fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
		let mut selected = BOOL(0);
		let mut descriptor = None;
		unsafe {
			self.state
				.descriptor
				.GetStreamDescriptorByIndex(0, &mut selected, &mut descriptor)?;
		}
		descriptor.ok_or_else(|| err(E_NOINTERFACE))
	}
	fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
		let slot = self.state.next_slot.fetch_add(1, Ordering::Relaxed) % SURFACE_SLOTS;
		let read = self.state.slots[slot].sample()?;
		let texture = open_surface(&self.state, slot)?.ok_or_else(|| err(MF_E_NOT_INITIALIZED))?;
		drop(read);
		let buffer = unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, 0, false)? };
		let length = unsafe { buffer.GetMaxLength()? };
		unsafe {
			buffer.SetCurrentLength(length)?;
		}
		let sample = unsafe { MFCreateSample()? };
		unsafe {
			sample.AddBuffer(&buffer)?;
			sample.SetSampleTime(MFGetSystemTime())?;
			sample.SetSampleDuration(self.state.duration)?;
			if let Some(token) = token.as_ref() {
				sample.SetUnknown(&MFSampleExtension_Token, token)?;
			}
			self.state
				.stream_queue
				.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)?;
		}
		Ok(())
	}
}

impl IKsControl_Impl for MediaStream_Impl {
	fn KsProperty(
		&self,
		_property: *const KSIDENTIFIER,
		_property_length: u32,
		_property_data: *mut c_void,
		_data_length: u32,
		_bytes_returned: *mut u32,
	) -> Result<()> {
		Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_SET_NOT_FOUND.0,
		)))
	}
	fn KsMethod(
		&self,
		_method: *const KSIDENTIFIER,
		_method_length: u32,
		_method_data: *mut c_void,
		_data_length: u32,
		_bytes_returned: *mut u32,
	) -> Result<()> {
		Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_SET_NOT_FOUND.0,
		)))
	}
	fn KsEvent(
		&self,
		_event: *const KSIDENTIFIER,
		_event_length: u32,
		_event_data: *mut c_void,
		_data_length: u32,
		_bytes_returned: *mut u32,
	) -> Result<()> {
		Err(err(HRESULT::from_win32(
			windows::Win32::Foundation::ERROR_SET_NOT_FOUND.0,
		)))
	}
}

/// Open the named surface on the source's D3D11 device. This function is kept
/// separate so a missing producer is reported as a camera error instead of
/// returning a black CPU sample.
fn adapter_luid(device: &ID3D11Device) -> Result<u64> {
	let dxgi: IDXGIDevice = device.cast()?;
	let adapter = unsafe { dxgi.GetAdapter()? };
	let desc = unsafe { adapter.GetDesc()? };
	Ok(u64::from(desc.AdapterLuid.LowPart) | (u64::from(desc.AdapterLuid.HighPart as u32) << 32))
}

fn create_device(adapter_luid: u64) -> Result<ID3D11Device> {
	let mut device = None;
	unsafe {
		let (adapter, driver) = if adapter_luid == 0 {
			(None, D3D_DRIVER_TYPE_HARDWARE)
		} else {
			let luid = windows::Win32::Foundation::LUID {
				LowPart: adapter_luid as u32,
				HighPart: (adapter_luid >> 32) as i32,
			};
			let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
			(
				Some(factory.EnumAdapterByLuid::<IDXGIAdapter>(luid)?),
				D3D_DRIVER_TYPE_UNKNOWN,
			)
		};
		D3D11CreateDevice(
			adapter.as_ref(),
			driver,
			HMODULE::default(),
			D3D11_CREATE_DEVICE_BGRA_SUPPORT,
			Some(&[D3D_FEATURE_LEVEL_11_0]),
			D3D11_SDK_VERSION,
			Some(&mut device),
			None,
			None,
		)?;
	}
	device.ok_or_else(|| err(E_NOINTERFACE))
}

fn open_surface(state: &SourceState, slot: usize) -> Result<Option<ID3D11Texture2D>> {
	let device: ID3D11Device = if let Some(manager) = state.manager.lock().unwrap().clone() {
		let handle = unsafe { manager.OpenDeviceHandle()? };
		let device = (|| {
			let mut raw = std::ptr::null_mut();
			unsafe {
				manager.GetVideoService(handle, &ID3D11Device::IID, &mut raw)?;
			}
			if raw.is_null() {
				return Err(err(E_NOINTERFACE));
			}
			Ok(unsafe { ID3D11Device::from_raw(raw.cast()) })
		})();
		unsafe {
			manager.CloseDeviceHandle(handle)?;
		}
		let device = device?;
		if state.adapter_luid != 0 && adapter_luid(&device).ok() != Some(state.adapter_luid) {
			tracing::warn!("Media Foundation selected a different adapter, using the cross-adapter camera copy");
			let source_device = create_device(state.adapter_luid)?;
			return cross_adapter_copy(&source_device, &device, slot);
		} else {
			device
		}
	} else {
		create_device(state.adapter_luid)?
	};
	let device1: ID3D11Device1 = device.cast()?;
	let name = wide(&surface_name(slot));
	match unsafe { device1.OpenSharedResourceByName::<_, ID3D11Texture2D>(PCWSTR(name.as_ptr()), 0x8000_0000) } {
		Ok(resource) => {
			let resource: ID3D11Texture2D = resource.cast()?;
			Ok(Some(copy_on_device(&device, resource)?))
		}
		Err(error) if error.code() == windows::core::HRESULT(0x80070002u32 as i32) => Ok(None),
		Err(error) => Err(error),
	}
}

fn copy_on_device(device: &ID3D11Device, source: ID3D11Texture2D) -> Result<ID3D11Texture2D> {
	let mut desc = D3D11_TEXTURE2D_DESC::default();
	unsafe { source.GetDesc(&mut desc) };
	desc.Usage = D3D11_USAGE_DEFAULT;
	desc.CPUAccessFlags = 0;
	desc.MiscFlags = 0;
	let mut destination = None;
	unsafe { device.CreateTexture2D(&desc, None, Some(&mut destination))? };
	let destination = destination.ok_or_else(|| err(E_NOINTERFACE))?;
	let context = unsafe { device.GetImmediateContext()? };
	// CopyResource enqueues work. Hold the read lease until the GPU signals completion.
	let context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext3 = context.cast()?;
	let complete = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
	unsafe {
		context.CopyResource(&destination, &source);
		context.Flush1(
			windows::Win32::Graphics::Direct3D11::D3D11_CONTEXT_TYPE_ALL,
			Some(complete),
		);
		let status = WaitForSingleObject(complete, INFINITE);
		CloseHandle(complete)?;
		if status != windows::Win32::Foundation::WAIT_OBJECT_0 {
			return Err(windows::core::Error::from_thread());
		}
		device.GetDeviceRemovedReason()?;
	}
	Ok(destination)
}

/// CPU-mediated fallback for a dual-GPU system. The shared DXGI resource is
/// opened on Studio's adapter, copied through a staging texture, and uploaded
/// to a texture owned by Frame Server's adapter. This keeps the MF sample on
/// its device even when cross-adapter shared handles are unavailable.
fn cross_adapter_copy(
	source: &ID3D11Device,
	destination: &ID3D11Device,
	slot: usize,
) -> Result<Option<ID3D11Texture2D>> {
	let source1: ID3D11Device1 = source.cast()?;
	let name = wide(&surface_name(slot));
	let shared: ID3D11Texture2D =
		match unsafe { source1.OpenSharedResourceByName::<_, ID3D11Texture2D>(PCWSTR(name.as_ptr()), 0x8000_0000) } {
			Ok(texture) => texture.cast()?,
			Err(error) if error.code() == windows::core::HRESULT(0x80070002u32 as i32) => return Ok(None),
			Err(error) => return Err(error),
		};
	let mut desc = D3D11_TEXTURE2D_DESC::default();
	unsafe { shared.GetDesc(&mut desc) };
	let mut staging_desc = desc;
	staging_desc.Usage = D3D11_USAGE_STAGING;
	staging_desc.BindFlags = 0;
	staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
	staging_desc.MiscFlags = 0;
	let mut staging = None;
	unsafe { source.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
	let staging = staging.ok_or_else(|| err(E_NOINTERFACE))?;
	let source_context = unsafe { source.GetImmediateContext()? };
	unsafe {
		source_context.CopyResource(&staging, &shared);
	}

	let mut output = None;
	let mut output_desc = desc;
	output_desc.Usage = D3D11_USAGE_DEFAULT;
	output_desc.CPUAccessFlags = 0;
	output_desc.MiscFlags = 0;
	unsafe { destination.CreateTexture2D(&output_desc, None, Some(&mut output))? };
	let output = output.ok_or_else(|| err(E_NOINTERFACE))?;
	let destination_context = unsafe { destination.GetImmediateContext()? };
	unsafe {
		let mut mapped = Default::default();
		source_context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
		destination_context.UpdateSubresource(&output, 0, None, mapped.pData, mapped.RowPitch, 0);
		source_context.Unmap(&staging, 0);
	}
	Ok(Some(output))
}

#[implement(IClassFactory)]
struct Factory {
	_live: Live,
}

impl IClassFactory_Impl for Factory_Impl {
	fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, value: *mut *mut c_void) -> Result<()> {
		if !outer.is_null() {
			return Err(err(E_INVALIDARG));
		}
		if value.is_null() {
			return Err(err(E_POINTER));
		}
		let activator: IMFActivate = Activator::new()?.into();
		unsafe { activator.query(riid, value).ok() }
	}
	fn LockServer(&self, _lock: BOOL) -> Result<()> {
		Ok(())
	}
}

/// COM entry point used by `MFCreateVirtualCamera`'s source activation.
///
/// # Safety
///
/// COM calls this export with valid interface and output pointers. The
/// function checks for null pointers before dereferencing them.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
	clsid: *const GUID,
	riid: *const GUID,
	value: *mut *mut c_void,
) -> HRESULT {
	if clsid.is_null() || riid.is_null() || value.is_null() {
		return E_POINTER;
	}
	if unsafe { *clsid } != CLSID {
		return E_NOINTERFACE;
	}
	let factory: IClassFactory = Factory { _live: Live::new() }.into();
	unsafe { factory.query(riid, value) }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
	if LIVE_OBJECTS.load(Ordering::Acquire) == 0 {
		S_OK
	} else {
		windows::Win32::Foundation::S_FALSE
	}
}

#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> HRESULT {
	match dll_path().and_then(|path| register_machine(&path)) {
		Ok(()) => S_OK,
		Err(error) => error.code(),
	}
}

#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
	if let Err(error) = unsafe { unregister_com(HKEY_CURRENT_USER) } {
		return error.code();
	}
	match unsafe { unregister_com(HKEY_LOCAL_MACHINE) } {
		Ok(()) => S_OK,
		Err(error) => error.code(),
	}
}

/// Names exposed to Studio's native hand-off. The actual resource allocation
/// remains in `moq-studio`, which owns the wgpu device and can create a D3D12
/// texture from its HAL safely.
pub fn config_name() -> &'static str {
	CONFIG_NAME
}

pub struct Surface {
	resource: ID3D12Resource,
	handle: windows::Win32::Foundation::HANDLE,
}

unsafe impl Send for Surface {}

impl Surface {
	pub fn resource(&self) -> ID3D12Resource {
		self.resource.clone()
	}
}

impl Drop for Surface {
	fn drop(&mut self) {
		let _ = unsafe { CloseHandle(self.handle) };
	}
}

/// Allocate the shared BGRA surface Studio renders into. The resource is
/// simultaneous-access because the frame-server D3D11 device reads it after
/// Studio's queue submission has completed. The named handle stays open for
/// the camera lifetime so the source can resolve the name reliably.
pub fn create_surface(device: &ID3D12Device, width: u32, height: u32, slot: usize) -> Result<Surface> {
	let heap = D3D12_HEAP_PROPERTIES {
		Type: D3D12_HEAP_TYPE_DEFAULT,
		CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
		MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
		CreationNodeMask: 0,
		VisibleNodeMask: 0,
	};
	let desc = D3D12_RESOURCE_DESC {
		Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
		Alignment: 0,
		Width: u64::from(width),
		Height: height,
		DepthOrArraySize: 1,
		MipLevels: 1,
		Format: DXGI_FORMAT_B8G8R8A8_UNORM,
		SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
		Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
		Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
	};
	let mut resource = None;
	unsafe {
		device.CreateCommittedResource(
			&heap,
			D3D12_HEAP_FLAG_SHARED,
			&desc,
			D3D12_RESOURCE_STATE_COMMON,
			None,
			&mut resource,
		)?;
	}
	let resource = resource.ok_or_else(|| err(E_NOINTERFACE))?;
	let name = wide(&surface_name(slot));
	let security = ObjectSecurity::new()?;
	let handle = unsafe {
		device.CreateSharedHandle(
			&resource,
			Some(security.pointer()),
			GENERIC_ALL.0,
			PCWSTR(name.as_ptr()),
		)?
	};
	Ok(Surface { resource, handle })
}
