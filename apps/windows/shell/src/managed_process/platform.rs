//! Windows-only ownership primitives. No shell, elevation, breakaway, or taskkill fallback.
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{ErrorKind, Read},
    mem::{size_of, zeroed},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::Arc,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER,
        ERROR_NO_DATA, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    },
    System::{
        JobObjects::{
            CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Pipes::{CreatePipe, PeekNamedPipe},
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
            ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
            WaitForSingleObject,
        },
    },
};
use zeroize::Zeroizing;

fn error(name: &str) -> String {
    format!("{name} (win32={})", unsafe { GetLastError() })
}

struct Handle(HANDLE);
// Owned kernel handles are usable from any thread. No handle is inherited except whitelisted stdio.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Handle {
    fn new(raw: HANDLE, operation: &str) -> Result<Self, String> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            Err(error(operation))
        } else {
            Ok(Self(raw))
        }
    }
    fn into_file(self) -> File {
        let raw = self.0;
        std::mem::forget(self);
        unsafe { File::from_raw_handle(raw) }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    volume: u32,
    index: u64,
}

/// A read handle denying both writes and deletion pins the exact executable while it is verified.
/// The caller must verify its trusted release digest *after* acquiring this lease.
pub(crate) struct LockedImage {
    _file: File,
    path: PathBuf,
    identity: FileIdentity,
    machine: u16,
}
impl LockedImage {
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            return Err("managedImagePathInvalid".into());
        }
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|_| "managedImageLockUnavailable".to_owned())?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("managedImageNotFile".into());
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(error("managedImageIdentityUnavailable"));
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("managedImageReparsePointDenied".into());
        }
        let mut buffer = vec![0u16; 32768];
        let count = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if count == 0 || count >= buffer.len() {
            return Err(error("managedImagePathUnavailable"));
        }
        let path = PathBuf::from(OsString::from_wide(&buffer[..count]));
        let identity = FileIdentity {
            volume: info.dwVolumeSerialNumber,
            index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
        };
        let mut dos = [0u8; 64];
        if file.seek_read(&mut dos, 0).ok() != Some(dos.len()) || &dos[..2] != b"MZ" {
            return Err("managedImagePeInvalid".into());
        }
        let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
        let mut pe = [0u8; 6];
        if offset > 1024 * 1024
            || file.seek_read(&mut pe, offset).ok() != Some(pe.len())
            || &pe[..4] != b"PE\0\0"
        {
            return Err("managedImagePeInvalid".into());
        }
        let machine = u16::from_le_bytes([pe[4], pe[5]]);
        if !matches!(machine, 0x8664 | 0xaa64) {
            return Err("managedImageArchitectureUnsupported".into());
        }
        Ok(Self {
            _file: file,
            path,
            identity,
            machine,
        })
    }
    pub(super) fn machine(&self) -> u16 {
        self.machine
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    /// Read-only, deny-write/delete file handle. Clone this handle for digest calculation while
    /// retaining the snapshot's Arc lease, rather than reopening an unpinned pathname.
    pub(crate) fn file(&self) -> &File {
        &self._file
    }
    pub(super) fn same_file(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

pub(super) fn same_file(first: &File, second: &File) -> Result<bool, String> {
    fn identity(file: &File) -> Result<FileIdentity, String> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(error("managedFileIdentityUnavailable"));
        }
        Ok(FileIdentity {
            volume: info.dwVolumeSerialNumber,
            index: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
        })
    }
    Ok(identity(first)? == identity(second)?)
}

pub(super) struct Job {
    handle: Handle,
}
impl Job {
    pub(super) fn new() -> Result<Self, String> {
        let handle = Handle::new(
            unsafe { CreateJobObjectW(null(), null()) },
            "managedJobCreateFailed",
        )?;
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        // In particular neither BREAKAWAY_OK nor SILENT_BREAKAWAY_OK is set. A replacement can
        // leave NarraFork's inner breakaway job, but Windows retains it in this outer job.
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                handle.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(error("managedJobLimitsFailed"));
        }
        let mut actual: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        if unsafe {
            QueryInformationJobObject(
                handle.0,
                JobObjectExtendedLimitInformation,
                &mut actual as *mut _ as *mut _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                null_mut(),
            )
        } == 0
            || actual.BasicLimitInformation.LimitFlags != JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        {
            return Err("managedJobLimitsNotEnforced".into());
        }
        Ok(Self { handle })
    }
    pub(super) fn contains(&self, process: &Process) -> bool {
        let mut belongs = 0;
        unsafe {
            IsProcessInJob(process.handle.0, self.handle.0, &mut belongs) != 0 && belongs != 0
        }
    }
    pub(super) fn terminate(&self) {
        unsafe {
            TerminateJobObject(self.handle.0, 1);
        }
    }
    pub(super) fn pids(&self) -> Result<Vec<u32>, String> {
        // Aligned ULONG_PTR storage, a bounded job snapshot, and no silent truncation.
        let mut storage = vec![0usize; 1 + 8192];
        let bytes = (storage.len() * size_of::<usize>()) as u32;
        if unsafe {
            QueryInformationJobObject(
                self.handle.0,
                JobObjectBasicProcessIdList,
                storage.as_mut_ptr() as *mut _,
                bytes,
                null_mut(),
            )
        } == 0
        {
            return Err(error("managedJobProcessSnapshotFailed"));
        }
        let raw = storage.as_ptr() as *const u32;
        let assigned = unsafe { raw.read() } as usize;
        let count = unsafe { raw.add(1).read() } as usize;
        if count > 8192 || assigned > count {
            return Err("managedJobProcessSnapshotIncomplete".into());
        }
        let entries = unsafe {
            std::slice::from_raw_parts(
                (storage.as_ptr() as *const u8).add(8) as *const usize,
                count,
            )
        };
        entries
            .iter()
            .map(|&pid| u32::try_from(pid).map_err(|_| "managedJobPidInvalid".into()))
            .collect()
    }
}

/// Keep a rejected PID tied to this real kernel process until it leaves the job. Otherwise a
/// recycled PID could cause an unrelated later successor to inherit a cached rejection.
pub(super) struct PidLease {
    _handle: Handle,
}
impl PidLease {
    pub(super) fn open(job: &Job, pid: u32) -> Result<Self, String> {
        let handle = Handle::new(
            unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            },
            "managedPidLeaseUnavailable",
        )?;
        let mut belongs = 0;
        if unsafe { IsProcessInJob(handle.0, job.handle.0, &mut belongs) } == 0 || belongs == 0 {
            return Err("managedPidLeaseOutsideJob".into());
        }
        Ok(Self { _handle: handle })
    }
}

/// A replacement can exit between the spawn log and the first job snapshot. An absent
/// member alone does not prove exit. Access denied or a live outside process fails closed.
pub(super) fn exited(pid: u32) -> bool {
    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        return unsafe { GetLastError() } == ERROR_INVALID_PARAMETER;
    }
    let handle = Handle(raw);
    unsafe { WaitForSingleObject(handle.0, 0) == WAIT_OBJECT_0 }
}

/// The original process handle prevents PID reuse from changing which process we supervise.
pub(super) struct Process {
    handle: Handle,
    pub(super) pid: u32,
    pub(super) image: Arc<LockedImage>,
}
impl Process {
    pub(super) fn running(&self) -> Result<bool, String> {
        match unsafe { WaitForSingleObject(self.handle.0, 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(error("managedProcessWaitFailed")),
        }
    }
    pub(super) fn exit_code(&self) -> Option<u32> {
        if self.running().ok()? {
            return None;
        }
        let mut code = 0;
        (unsafe { GetExitCodeProcess(self.handle.0, &mut code) } != 0).then_some(code)
    }
    fn image_path(handle: HANDLE) -> Result<PathBuf, String> {
        let mut value = vec![0u16; 32768];
        let mut count = value.len() as u32;
        if unsafe { QueryFullProcessImageNameW(handle, 0, value.as_mut_ptr(), &mut count) } == 0 {
            return Err(error("managedProcessImageUnavailable"));
        }
        Ok(PathBuf::from(OsString::from_wide(&value[..count as usize])))
    }
    pub(super) fn adopt(
        job: &Job,
        pid: u32,
        directory: &Path,
        machine: u16,
    ) -> Result<Self, String> {
        let handle = Handle::new(
            unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            },
            "managedReplacementOpenFailed",
        )?;
        let mut belongs = 0;
        if unsafe { IsProcessInJob(handle.0, job.handle.0, &mut belongs) } == 0 || belongs == 0 {
            return Err("managedReplacementOutsideJob".into());
        }
        let image = Arc::new(LockedImage::open(&Self::image_path(handle.0)?)?);
        if image.path.parent() != Some(directory)
            || release_version(image.path()).is_none()
            || image.machine != machine
        {
            return Err("managedReplacementImageDenied".into());
        }
        let process = Self { handle, pid, image };
        if !process.running()? || !job.contains(&process) {
            return Err("managedReplacementNotRunning".into());
        }
        Ok(process)
    }
}

pub(super) struct Spawned {
    pub(super) process: Process,
    pub(super) stdout: File,
    pub(super) stderr: File,
}

fn wide(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut result: Vec<_> = value.encode_wide().collect();
    if result.contains(&0) {
        return Err("managedProcessInputContainsNul".into());
    }
    result.push(0);
    Ok(result)
}
fn quote(value: &OsStr, output: &mut Vec<u16>) -> Result<(), String> {
    output.push(b'"' as u16);
    let mut slashes = 0;
    for unit in value.encode_wide() {
        if unit == 0 {
            return Err("managedProcessInputContainsNul".into());
        }
        if unit == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        output.extend(std::iter::repeat_n(
            b'\\' as u16,
            if unit == b'"' as u16 {
                slashes * 2 + 1
            } else {
                slashes
            },
        ));
        slashes = 0;
        output.push(unit);
    }
    output.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    output.push(b'"' as u16);
    Ok(())
}
fn environment(home: &Path, token: &str) -> Result<Zeroizing<Vec<u16>>, String> {
    // Only the service/tools' environment changes. This is a private work home, not an OS-account
    // change or a security sandbox; the parent Connector retains its real profile/credentials.
    let workspace_home = home
        .parent()
        .ok_or_else(|| "managedHomeInvalid".to_owned())?
        .join("workspaces");
    let temporary_home = home.join("tmp");
    for path in [&workspace_home, &temporary_home] {
        let metadata =
            std::fs::symlink_metadata(path).map_err(|_| "managedWorkHomeUnavailable".to_owned())?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("managedWorkHomeReparsePointDenied".into());
        }
    }
    let mut variables = BTreeMap::<String, (OsString, OsString)>::new();
    for (key, value) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        // Never inherit a manager/restart takeover or an unsafe lock override from our launcher.
        if matches!(
            upper.as_str(),
            // NF treats PORT or --port as a hard requirement. The preferred port is already
            // in server settings, so a reserved or busy port can fall back at startup.
            // A Windows update inherits argv and env. Forcing HOST would undo a live rebind
            // on the next update, potentially reopening a previously disabled LAN listener.
            "PORT"
                | "HOST"
                | "NARRAFORK_MANAGER_MANAGED"
                | "NARRAFORK_MANAGER_TOKEN"
                | "NARRAFORK_ALLOW_MULTIPLE"
                | "NARRAFORK_FORCE_UNLOCK"
        ) || upper.starts_with("NARRAFORK_GRACEFUL_RESTART_")
        {
            continue;
        }
        if upper.is_empty() || upper.contains('=') {
            continue;
        }
        variables.insert(upper, (key, value));
    }
    for (key, value) in [
        ("NARRAFORK_HOME", home.as_os_str().to_owned()),
        ("HOME", workspace_home.as_os_str().to_owned()),
        ("USERPROFILE", workspace_home.as_os_str().to_owned()),
        ("TMP", temporary_home.as_os_str().to_owned()),
        ("TEMP", temporary_home.as_os_str().to_owned()),
    ] {
        variables.insert(key.into(), (key.into(), value));
    }
    // Reserve its sorted position without copying the secret into an OsString or ordinary buffer.
    variables.insert(
        "NARRAFORK_MANAGER_TOKEN".into(),
        ("NARRAFORK_MANAGER_TOKEN".into(), OsString::new()),
    );
    let capacity = variables
        .iter()
        .try_fold(1usize, |total, (upper, (key, value))| {
            let value_units = if upper == "NARRAFORK_MANAGER_TOKEN" {
                token.encode_utf16().count()
            } else {
                value.encode_wide().count()
            };
            total
                .checked_add(key.encode_wide().count() + value_units + 2)
                .filter(|n| *n <= 512 * 1024)
                .ok_or_else(|| "managedProcessEnvironmentTooLarge".to_owned())
        })?;
    // Allocate once: reallocating after inserting the token would leave an unzeroized old copy.
    let mut result = Zeroizing::new(Vec::with_capacity(capacity));
    for (upper, (key, value)) in variables {
        let key_units = wide(&key)?;
        result.extend_from_slice(&key_units[..key_units.len() - 1]);
        result.push(b'=' as u16);
        if upper == "NARRAFORK_MANAGER_TOKEN" {
            result.extend(token.encode_utf16());
        } else {
            let units = wide(&value)?;
            result.extend_from_slice(&units[..units.len() - 1]);
        }
        result.push(0);
        if result.len() > 512 * 1024 {
            return Err("managedProcessEnvironmentTooLarge".into());
        }
    }
    result.push(0);
    Ok(result)
}

struct Attributes {
    storage: Vec<usize>,
    initialized: bool,
}
impl Attributes {
    fn new() -> Result<Self, String> {
        let mut bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut bytes);
        }
        if bytes == 0 || bytes > 65536 {
            return Err(error("managedJobAttributesUnsupported"));
        }
        let mut value = Self {
            storage: vec![0usize; bytes.div_ceil(size_of::<usize>())],
            initialized: false,
        };
        if unsafe { InitializeProcThreadAttributeList(value.pointer(), 2, 0, &mut bytes) } == 0 {
            return Err(error("managedJobAttributesFailed"));
        }
        value.initialized = true;
        Ok(value)
    }
    fn pointer(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr() as _
    }
    fn set(&mut self, attribute: u32, values: &mut [HANDLE]) -> Result<(), String> {
        if unsafe {
            UpdateProcThreadAttribute(
                self.pointer(),
                0,
                attribute as usize,
                values.as_mut_ptr() as *mut _,
                std::mem::size_of_val(values),
                null_mut(),
                null_mut(),
            )
        } == 0
        {
            return Err(error("managedJobAttributesFailed"));
        }
        Ok(())
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                DeleteProcThreadAttributeList(self.pointer());
            }
        }
    }
}
fn pipe() -> Result<(Handle, Handle), String> {
    let mut read = null_mut();
    let mut write = null_mut();
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 0,
    };
    if unsafe { CreatePipe(&mut read, &mut write, &security, 0) } == 0 {
        return Err(error("managedPipeCreateFailed"));
    }
    let read = Handle::new(read, "managedPipeCreateFailed")?;
    let write = Handle::new(write, "managedPipeCreateFailed")?;
    if unsafe { SetHandleInformation(write.0, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(error("managedPipeInheritanceFailed"));
    }
    Ok((read, write))
}

pub(super) fn spawn(
    job: &Job,
    image: Arc<LockedImage>,
    home: &Path,
    token: &str,
) -> Result<Spawned, String> {
    // Keep the original locked handle for identity checks across launch and self-update.
    let executable = dunce::simplified(&image.path);
    let application = wide(executable.as_os_str())?;
    let cwd = wide(home.as_os_str())?;
    let mut command = Vec::new();
    quote(executable.as_os_str(), &mut command)?;
    command.push(b' ' as u16);
    quote(OsStr::new("--serve"), &mut command)?;
    if command.len() >= 32767 {
        return Err("managedProcessCommandTooLong".into());
    }
    command.push(0);
    let mut env = environment(home, token)?;
    let (stdout, stdout_write) = pipe()?;
    let (stderr, stderr_write) = pipe()?;
    let stdin = OpenOptions::new()
        .read(true)
        .open("NUL")
        .map_err(|_| "managedStdinUnavailable".to_owned())?;
    if unsafe {
        SetHandleInformation(
            stdin.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    } == 0
    {
        return Err(error("managedStdinInheritanceFailed"));
    }
    let mut inherited = [stdin.as_raw_handle(), stdout_write.0, stderr_write.0];
    let mut jobs = [job.handle.0];
    let mut attributes = Attributes::new()?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &mut inherited)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &mut jobs)?;
    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = inherited[0];
    startup.StartupInfo.hStdOutput = inherited[1];
    startup.StartupInfo.hStdError = inherited[2];
    startup.lpAttributeList = attributes.pointer();
    let mut information: PROCESS_INFORMATION = unsafe { zeroed() };
    // JOB_LIST makes membership atomic with creation, including if Connector dies before resume.
    // Unsupported/restricted hosts fail closed; there is deliberately no ordinary-spawn fallback.
    if unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            env.as_mut_ptr() as *const _,
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut information,
        )
    } == 0
    {
        return Err(error("managedProcessCreateFailed"));
    }
    drop(env);
    let handle = Handle::new(information.hProcess, "managedProcessHandleUnavailable")?;
    let thread = Handle::new(information.hThread, "managedThreadHandleUnavailable")?;
    let process = Process {
        handle,
        pid: information.dwProcessId,
        image,
    };
    let actual = LockedImage::open(&Process::image_path(process.handle.0)?);
    if !job.contains(&process) || !actual.is_ok_and(|p| p.identity == process.image.identity) {
        job.terminate();
        return Err("managedProcessOwnershipNotEstablished".into());
    }
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        job.terminate();
        return Err(error("managedProcessResumeFailed"));
    }
    Ok(Spawned {
        process,
        stdout: stdout.into_file(),
        stderr: stderr.into_file(),
    })
}

/// Canonical release identity, including NarraFork's non-overwriting `-prepared[-N]` suffix.
pub(super) fn release_version(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let rest = name.strip_prefix("narrafork-")?;
    let (version, platform) = rest.split_once("-windows-")?;
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
    {
        return None;
    }
    // Native ARM64 Windows may be running an x64 Connector under emulation. The process's real
    // PE machine (checked by adopt) determines compatibility, never the supervisor's cfg alone.
    let rest = platform
        .strip_prefix("arm64")
        .or_else(|| platform.strip_prefix("x64"))?
        .strip_suffix(".exe")?;
    let rest = rest.strip_prefix("-baseline").unwrap_or(rest);
    if !rest.is_empty() {
        let prepared = format!("-{version}-prepared");
        let tail = rest.strip_prefix(&prepared)?;
        if !tail.is_empty()
            && !tail
                .strip_prefix('-')
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
    }
    Some(version.to_owned())
}

#[derive(Clone)]
pub(super) struct TcpRow {
    pub(super) local: SocketAddr,
    pub(super) remote: SocketAddr,
    pub(super) state: u32,
    pub(super) pid: u32,
}
impl TcpRow {
    pub(super) fn probe_address(&self) -> Option<SocketAddr> {
        if self.state != 2 {
            return None;
        } // MIB_TCP_STATE_LISTEN
        let address = match self.local.ip() {
            IpAddr::V4(ip) if ip == Ipv4Addr::LOCALHOST || ip.is_unspecified() => {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            }
            IpAddr::V6(ip) if ip.is_loopback() || ip.is_unspecified() => {
                IpAddr::V6(Ipv6Addr::LOCALHOST)
            }
            _ => return None,
        };
        Some(SocketAddr::new(address, self.local.port()))
    }
    pub(super) fn matches_pair(&self, local: SocketAddr, remote: SocketAddr) -> bool {
        let matches = |observed: SocketAddr, target: SocketAddr| {
            observed == target
                || (target.is_ipv4()
                    && observed.port() == target.port()
                    && observed.ip().to_canonical() == target.ip())
        };
        matches(self.local, local) && matches(self.remote, remote)
    }
    pub(super) fn is_connection(&self, server: SocketAddr, client: SocketAddr) -> bool {
        self.state == 5 && self.matches_pair(server, client)
    }
}
fn table(family: u32) -> Result<Vec<usize>, String> {
    let mut bytes = 0;
    let status = unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut bytes,
            0,
            family,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    if status != 0 && status != ERROR_INSUFFICIENT_BUFFER {
        return Err(format!("managedTcpSnapshotFailed (win32={status})"));
    }
    for _ in 0..4 {
        if bytes < 4 || bytes > 4 * 1024 * 1024 {
            return Err("managedTcpSnapshotTooLarge".into());
        }
        let mut storage = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let status = unsafe {
            GetExtendedTcpTable(
                storage.as_mut_ptr() as *mut _,
                &mut bytes,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status == 0 {
            return Ok(storage);
        }
        if status != ERROR_INSUFFICIENT_BUFFER {
            return Err(format!("managedTcpSnapshotFailed (win32={status})"));
        }
    }
    Err("managedTcpSnapshotContended".into())
}
pub(super) fn tcp_rows() -> Result<Vec<TcpRow>, String> {
    let mut rows = Vec::new();
    for family in [AF_INET as u32, AF_INET6 as u32] {
        let storage = table(family)?;
        let raw = storage.as_ptr() as *const u8;
        let count = unsafe { (raw as *const u32).read() } as usize;
        let row_size = if family == AF_INET as u32 {
            size_of::<MIB_TCPROW_OWNER_PID>()
        } else {
            size_of::<MIB_TCP6ROW_OWNER_PID>()
        };
        if count > (storage.len() * size_of::<usize>() - 4) / row_size {
            return Err("managedTcpSnapshotInvalid".into());
        }
        for index in 0..count {
            let raw = unsafe { raw.add(4 + index * row_size) };
            if family == AF_INET as u32 {
                let row = unsafe { (raw as *const MIB_TCPROW_OWNER_PID).read_unaligned() };
                rows.push(TcpRow {
                    local: SocketAddr::new(
                        Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).into(),
                        u16::from_be(row.dwLocalPort as u16),
                    ),
                    remote: SocketAddr::new(
                        Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()).into(),
                        u16::from_be(row.dwRemotePort as u16),
                    ),
                    state: row.dwState,
                    pid: row.dwOwningPid,
                });
            } else {
                let row = unsafe { (raw as *const MIB_TCP6ROW_OWNER_PID).read_unaligned() };
                rows.push(TcpRow {
                    local: SocketAddr::V6(std::net::SocketAddrV6::new(
                        Ipv6Addr::from(row.ucLocalAddr),
                        u16::from_be(row.dwLocalPort as u16),
                        0,
                        row.dwLocalScopeId,
                    )),
                    remote: SocketAddr::V6(std::net::SocketAddrV6::new(
                        Ipv6Addr::from(row.ucRemoteAddr),
                        u16::from_be(row.dwRemotePort as u16),
                        0,
                        row.dwRemoteScopeId,
                    )),
                    state: row.dwState,
                    pid: row.dwOwningPid,
                });
            }
        }
    }
    Ok(rows)
}

/// Peek before reading: never block the host/supervisor waiting for a newline or pipe EOF.
pub(super) fn read_pipe(file: &mut File, output: &mut [u8]) -> Result<Option<usize>, String> {
    let mut available = 0;
    if unsafe {
        PeekNamedPipe(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        return match unsafe { GetLastError() } {
            ERROR_BROKEN_PIPE | ERROR_NO_DATA => Ok(None),
            code => Err(format!("managedLogPipeFailed (win32={code})")),
        };
    }
    if available == 0 {
        return Ok(Some(0));
    }
    let length = output.len().min(available as usize);
    match file.read(&mut output[..length]) {
        Ok(0) => Ok(None),
        Ok(n) => Ok(Some(n)),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(None),
        Err(_) => Err("managedLogReadFailed".into()),
    }
}
