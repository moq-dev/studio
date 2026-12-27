//! COM source and DXGI hand-off used by the Windows 11 frame server.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{
	CloseHandle, E_ACCESSDENIED, E_INVALIDARG, E_NOINTERFACE, E_POINTER, GENERIC_ALL, HMODULE, INVALID_HANDLE_VALUE,
	S_OK, WIN32_ERROR,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
	D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11Device1,
	ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{
	D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
	D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
	D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
	D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::KernelStreaming::PINNAME_VIDEO_CAPTURE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl, StructuredStorage::PROPVARIANT};
use windows::Win32::System::LibraryLoader::{
	GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Memory::{
	CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Registry::{
	HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
	RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement};

/// Stable source id passed to `MFCreateVirtualCamera` and registered in COM.
pub const CLSID: GUID = GUID::from_u128(0x6f1b9a7c_ef4c_4db0_8d0e_8c6b9a6a9f27);

/// The names are global so the Frame Server services can open the resources
/// even though they run outside Studio's user session. The installer grants
/// the source DLL and Studio directory read/execute access to those services.
const SURFACE_NAME: &str = "Global\\moq-studio-vcam-surface";
const CONFIG_NAME: &str = "Global\\moq-studio-vcam-config";
const REQUEST_NAME: &str = "Global\\moq-studio-vcam-request";
const READY_NAME: &str = "Global\\moq-studio-vcam-ready";
const FRIENDLY_NAME: &str = "kixel.live Studio";
const CLSID_TEXT: &str = "{6f1b9a7c-ef4c-4db0-8d0e-8c6b9a6a9f27}";

const HNS_PER_SECOND: i64 = 10_000_000;

fn wide(value: &str) -> Vec<u16> {
	value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn err(code: HRESULT) -> windows::core::Error {
	windows::core::Error::from(code)
}

/// The event is auto-reset. Every `RequestSample` wakes Studio's producer for
/// one frame, which keeps the copy path idle while no application is reading.
pub fn request_event() -> Result<windows::Win32::Foundation::HANDLE> {
	let name = wide(REQUEST_NAME);
	unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())) }
}

/// Open the auto-reset event Studio signals after copying a requested frame.
pub fn ready_event() -> Result<windows::Win32::Foundation::HANDLE> {
	let name = wide(READY_NAME);
	unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())) }
}

#[derive(Clone, Copy)]
struct Config {
	width: u32,
	height: u32,
	framerate: u32,
}

/// Publish the current canvas before activating the source DLL.
pub fn write_config(width: u32, height: u32, framerate: u32) -> Result<()> {
	if width == 0 || height == 0 || framerate == 0 {
		return Err(err(E_INVALIDARG));
	}
	let name = wide(CONFIG_NAME);
	let mapping =
		unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, 12, PCWSTR(name.as_ptr()))? };
	let view = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 12) };
	if view.Value.is_null() {
		unsafe {
			CloseHandle(mapping)?;
		}
		return Err(windows::core::Error::from_thread());
	}
	unsafe {
		std::ptr::write_unaligned(view.Value.cast::<u32>(), width);
		std::ptr::write_unaligned(view.Value.cast::<u32>().add(1), height);
		std::ptr::write_unaligned(view.Value.cast::<u32>().add(2), framerate);
		UnmapViewOfFile(view)?;
		CloseHandle(mapping)?;
	}
	Ok(())
}

fn read_config() -> Config {
	let name = wide(CONFIG_NAME);
	let Ok(mapping) = (unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())) }) else {
		return Config {
			width: 1280,
			height: 720,
			framerate: 30,
		};
	};
	let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 12) };
	let config = if view.Value.is_null() {
		Config {
			width: 1280,
			height: 720,
			framerate: 30,
		}
	} else {
		unsafe {
			Config {
				width: std::ptr::read_unaligned(view.Value.cast::<u32>()),
				height: std::ptr::read_unaligned(view.Value.cast::<u32>().add(1)),
				framerate: std::ptr::read_unaligned(view.Value.cast::<u32>().add(2)),
			}
		}
	};
	unsafe {
		if !view.Value.is_null() {
			let _ = UnmapViewOfFile(view);
		}
		let _ = CloseHandle(mapping);
	}
	if config.width == 0 || config.height == 0 || config.framerate == 0 {
		Config {
			width: 1280,
			height: 720,
			framerate: 30,
		}
	} else {
		config
	}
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

fn elevate_registration(path: &[u16]) -> Result<()> {
	let mut module = vec![0u16; 32_768];
	let length = unsafe { GetSystemDirectoryW(Some(&mut module)) } as usize;
	if length == 0 || length + 14 >= module.len() {
		return Err(windows::core::Error::from_thread());
	}
	module.truncate(length);
	module.extend("\\regsvr32.exe".encode_utf16());
	module.push(0);
	let mut args = wide(&format!("/s \"{}\"", String::from_utf16_lossy(&path[..path.len() - 1])));
	let mut execute = SHELLEXECUTEINFOW {
		cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
		fMask: SEE_MASK_NOCLOSEPROCESS,
		lpVerb: PCWSTR(wide("runas").as_ptr()),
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
}

// IMFVirtualCamera is created and released on the vcam worker thread. The
// wrapper is moved into that thread before any method is called.
unsafe impl Send for Camera {}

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
			let camera = MFCreateVirtualCamera(
				MFVirtualCameraType_SoftwareCameraSource,
				MFVirtualCameraLifetime_Session,
				MFVirtualCameraAccess_CurrentUser,
				PCWSTR(name.as_ptr()),
				PCWSTR(source.as_ptr()),
				None,
			)?;
			camera.Start(None)?;
			Ok(Camera { inner: camera })
		}
	};
	let result = match create() {
		Ok(camera) => Ok(camera),
		Err(error) if error.code() == E_ACCESSDENIED => match elevate_registration(&path) {
			Ok(()) => create(),
			Err(error) => Err(error),
		},
		Err(error) => Err(error),
	};
	if result.is_err() {
		unsafe {
			let _ = MFShutdown();
		}
	}
	result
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
		Ok(Self { attributes, source })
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
	request: windows::Win32::Foundation::HANDLE,
	ready: windows::Win32::Foundation::HANDLE,
	duration: i64,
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
		let descriptor = unsafe { MFCreateStreamDescriptor(0, &[Some(media_type)])? };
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
		let request = request_event()?;
		let ready = ready_event()?;
		Ok(Self {
			attributes,
			descriptor: presentation,
			queue,
			stream_queue,
			manager: Mutex::new(None),
			request,
			ready,
			duration: HNS_PER_SECOND / i64::from(framerate),
		})
	}
}

impl Drop for SourceState {
	fn drop(&mut self) {
		let _ = unsafe { CloseHandle(self.request) };
		let _ = unsafe { CloseHandle(self.ready) };
	}
}

#[implement(IMFMediaSourceEx)]
struct MediaSource {
	state: Arc<SourceState>,
	stream: Arc<StreamSlot>,
}

struct StreamSlot(Mutex<Option<IMFMediaStream>>);

unsafe impl Send for StreamSlot {}
unsafe impl Sync for StreamSlot {}

fn make_source(state: Arc<SourceState>) -> Result<IMFMediaSourceEx> {
	let stream_slot = Arc::new(StreamSlot(Mutex::new(None)));
	let source: IMFMediaSourceEx = MediaSource {
		state: state.clone(),
		stream: stream_slot.clone(),
	}
	.into();
	let stream: IMFMediaStream = MediaStream { state }.into();
	*stream_slot.0.lock().unwrap() = Some(stream);
	Ok(source)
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
		*self.state.manager.lock().unwrap() = Some(manager.unwrap().cast()?);
		Ok(())
	}
}

#[implement(IMFMediaStream)]
struct MediaStream {
	state: Arc<SourceState>,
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
		let source = make_source(self.state.clone())?;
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
		unsafe {
			SetEvent(self.state.request)?;
		}
		let result = unsafe { windows::Win32::System::Threading::WaitForSingleObject(self.state.ready, 1000) };
		if result != windows::Win32::Foundation::WAIT_OBJECT_0 {
			return Err(err(MF_E_NOT_INITIALIZED));
		}
		let texture = open_surface(&self.state)?.ok_or_else(|| err(MF_E_NOT_INITIALIZED))?;
		let buffer = unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, 0, false)? };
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

/// Open the named surface on the source's D3D11 device. This function is kept
/// separate so a missing producer is reported as a camera error instead of
/// returning a black CPU sample.
fn open_surface(state: &SourceState) -> Result<Option<ID3D11Texture2D>> {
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
		device?
	} else {
		let mut device = None;
		unsafe {
			D3D11CreateDevice(
				None,
				D3D_DRIVER_TYPE_HARDWARE,
				HMODULE::default(),
				D3D11_CREATE_DEVICE_BGRA_SUPPORT,
				Some(&[D3D_FEATURE_LEVEL_11_0]),
				D3D11_SDK_VERSION,
				Some(&mut device),
				None,
				None,
			)?;
		}
		device.ok_or_else(|| err(E_NOINTERFACE))?
	};
	let device1: ID3D11Device1 = device.cast()?;
	let name = wide(SURFACE_NAME);
	match unsafe { device1.OpenSharedResourceByName::<_, ID3D11Texture2D>(PCWSTR(name.as_ptr()), 0x8000_0000) } {
		Ok(resource) => Ok(Some(resource.cast()?)),
		Err(error) if error.code() == windows::core::HRESULT(0x80070002u32 as i32) => Ok(None),
		Err(error) => Err(error),
	}
}

#[implement(IClassFactory)]
struct Factory;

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
	let factory: IClassFactory = Factory.into();
	unsafe { factory.query(riid, value) }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
	// Keep the source DLL loaded for the lifetime of the Studio process. The
	// frame server can retain COM objects after the camera is removed, and a
	// premature unload would leave those objects executing unmapped code.
	windows::Win32::Foundation::S_FALSE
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
pub fn surface_name() -> &'static str {
	SURFACE_NAME
}
pub fn config_name() -> &'static str {
	CONFIG_NAME
}

/// Allocate the shared BGRA surface Studio renders into. The resource is
/// simultaneous-access because the frame-server D3D11 device reads it after
/// Studio's queue submission has completed. The named handle is closed here,
/// while both processes retain the resource through their COM references.
pub fn create_surface(device: &ID3D12Device, width: u32, height: u32) -> Result<ID3D12Resource> {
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
	let name = wide(SURFACE_NAME);
	let handle = unsafe { device.CreateSharedHandle(&resource, None, GENERIC_ALL.0, PCWSTR(name.as_ptr()))? };
	unsafe {
		CloseHandle(handle)?;
	}
	Ok(resource)
}
