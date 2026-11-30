use super::*;
use crate::ocr::native::MAX_AREA;
use std::{
    io,
    mem::{MaybeUninit, size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_INVALID, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::SECURITY_ATTRIBUTES,
    System::{
        JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        },
        ProcessStatus::K32GetMappedFileNameW,
        Threading::{
            CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
            EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
            STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

#[repr(C)]
struct SharedPage {
    request: WorkerRequest,
    reply: WorkerReply,
    text: [u8; MAX_TEXT],
    pixels: [u8; MAX_AREA],
}

fn last_error(operation: &str) -> OcrError {
    os_error(operation, io::Error::last_os_error())
}

struct Mapping(MEMORY_MAPPED_VIEW_ADDRESS);

impl Mapping {
    fn new(handle: HANDLE) -> Result<Self, OcrError> {
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, size_of::<SharedPage>()) };
        if view.Value.is_null() {
            return Err(last_error("Map OCR page"));
        }
        Ok(Self(view))
    }

    fn page(&self) -> *mut SharedPage {
        self.0.Value.cast()
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(self.0) };
    }
}

struct ProcessAttributes {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<MaybeUninit<usize>>,
}

impl ProcessAttributes {
    fn new() -> Result<Self, OcrError> {
        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut bytes) };
        if bytes == 0 {
            return Err(last_error("Size OCR process attributes"));
        }
        let mut storage = vec![MaybeUninit::<usize>::uninit(); bytes.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut bytes) } == 0 {
            return Err(last_error("Initialize OCR process attributes"));
        }
        Ok(Self {
            list,
            _storage: storage,
        })
    }
}

impl Drop for ProcessAttributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn launch_worker(mapping: &OwnedHandle, job: &OwnedHandle) -> Result<OwnedHandle, OcrError> {
    profiling::scope!("OCR start worker process");
    let exe = std::env::current_exe().map_err(|err| os_error("Locate OCR executable", err))?;
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mapping = mapping.as_raw_handle();
    let job = job.as_raw_handle();
    let attributes = ProcessAttributes::new()?;
    for (kind, value) in [
        (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &mapping),
        (PROC_THREAD_ATTRIBUTE_JOB_LIST, &job),
    ] {
        // Win32 borrows these two handle values for the lifetime of the list.
        if unsafe {
            UpdateProcThreadAttribute(
                attributes.list,
                0,
                kind as usize,
                ptr::from_ref(value).cast(),
                size_of_val(value),
                ptr::null_mut(),
                ptr::null(),
            )
        } == 0
        {
            return Err(last_error("Set OCR process attributes"));
        }
    }
    let command_suffix = format!("\" {SWITCH} {}", mapping as usize);
    let mut command: Vec<u16> = ['"' as u16]
        .into_iter()
        .chain(exe.as_os_str().encode_wide())
        .chain(command_suffix.encode_utf16())
        .chain([0])
        .collect();
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = attributes.list;
    let mut child = PROCESS_INFORMATION::default();
    if unsafe {
        CreateProcessW(
            path.as_ptr(),
            command.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            ptr::null(),
            ptr::null(),
            &startup.StartupInfo,
            &mut child,
        )
    } == 0
    {
        return Err(last_error("Start OCR worker"));
    }
    unsafe {
        drop(OwnedHandle::from_raw_handle(child.hThread));
        Ok(OwnedHandle::from_raw_handle(child.hProcess))
    }
}

pub(in crate::ocr::native) fn read(
    page: &GrayPage<'_>,
    language: Option<usize>,
    cancelled: &impl Fn() -> bool,
) -> Result<Reading, OcrError> {
    profiling::scope!("OCR subprocess and shared memory");
    let deadline = Instant::now() + TIMEOUT;
    check_active(deadline, cancelled)?;
    let inherit = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    };
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            &inherit,
            PAGE_READWRITE,
            0,
            size_of::<SharedPage>() as u32,
            ptr::null(),
        )
    };
    if handle.is_null() {
        return Err(last_error("Create OCR page"));
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mapping = Mapping::new(handle.as_raw_handle())?;
    let shared = mapping.page();
    // The parent owns the mapping contents until the worker starts.
    unsafe {
        (&raw mut (*shared).request).write(WorkerRequest::new(page, language));
        ptr::copy_nonoverlapping(
            page.pixels.as_ptr(),
            (&raw mut (*shared).pixels).cast(),
            page.pixels.len(),
        );
    }
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(last_error("Create OCR job"));
    }
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(last_error("Bound OCR worker lifetime"));
    }
    check_active(deadline, cancelled)?;
    let process = launch_worker(&handle, &job)?;
    {
        profiling::scope!("OCR wait for worker");
        loop {
            let interval = wait_interval(deadline, cancelled)?.as_millis().max(1) as u32;
            match unsafe { WaitForSingleObject(process.as_raw_handle(), interval) } {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT => (),
                _ => return Err(last_error("Wait for OCR worker")),
            }
        }
    }
    check_active(deadline, cancelled)?;
    let mut status = 1;
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut status) } == 0 {
        return Err(last_error("Read OCR exit status"));
    }
    if status != 0 {
        return Err(error(FAILED));
    }
    // Process exit synchronizes the reply, and the mapping still owns the bytes.
    let reply = unsafe { (&raw const (*shared).reply).read() };
    let mut text = vec![0; reply.text_len()?];
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const (*shared).text).cast(),
            text.as_mut_ptr(),
            text.len(),
        )
    };
    Ok(reading_from_worker(reply, text))
}

pub(in crate::ocr::native) fn run(argument: &str) -> Result<(), OcrError> {
    let handle = argument.parse::<usize>().map_err(|_| error(FAILED))? as HANDLE;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(error(FAILED));
    }
    let mapping = Mapping::new(handle)?;
    let shared = mapping.page();
    let mut name = [0u16; 260];
    if unsafe {
        K32GetMappedFileNameW(
            GetCurrentProcess(),
            shared.cast(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    } != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_FILE_INVALID as i32)
    {
        return Err(error(FAILED));
    }
    // Adopt the inherited handle only after validating its mapping.
    let _handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    // Copy from the IPC mapping before lending pixels to the recognizer.
    let request = unsafe { (&raw const (*shared).request).read() };
    let mut pixels = vec![0; request.pixel_count()?];
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const (*shared).pixels).cast(),
            pixels.as_mut_ptr(),
            pixels.len(),
        )
    };
    let reading = request.recognize(&pixels, Instant::now() + TIMEOUT)?;
    unsafe {
        ptr::copy_nonoverlapping(
            reading.text.as_ptr(),
            (&raw mut (*shared).text).cast(),
            reading.text.len(),
        );
        (&raw mut (*shared).reply).write(reading.reply);
    }
    Ok(())
}
