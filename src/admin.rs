use crate::index::{Catalog, Exclusions, walk};
use crate::storage::{read_u32, read_wide, write_wide};
use crate::win::{self, from_wide, wide};
use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoCreateGuid, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

pub(crate) enum Update {
    Scanning,
    Ready(u32),
    Failed(String),
}

pub(crate) struct Session {
    alive: Arc<AtomicBool>,
    catalog: Arc<Catalog>,
}

impl Session {
    pub fn start(
        catalog: Arc<Catalog>,
        exclusions: Vec<PathBuf>,
    ) -> (Self, mpsc::Receiver<Update>) {
        let alive = Arc::new(AtomicBool::new(true));
        let (events, receiver) = mpsc::channel();
        let session = Self {
            alive: Arc::clone(&alive),
            catalog: Arc::clone(&catalog),
        };
        thread::spawn(move || {
            if let Err(error) = start_worker(&alive, &catalog, &exclusions, &events)
                && alive.load(Ordering::Acquire)
            {
                let _ = events.send(Update::Failed(error.to_string()));
            }
        });
        (session, receiver)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.catalog.clear_admin();
    }
}

fn start_worker(
    alive: &AtomicBool,
    catalog: &Catalog,
    exclusions: &[PathBuf],
    events: &mpsc::Sender<Update>,
) -> io::Result<()> {
    // SAFETY: The pseudo-handle is only used for the current process, and CoCreateGuid
    // writes into an initialized GUID buffer.
    let process = unsafe { GetCurrentProcess() };
    if integrity_elevated(process)? {
        return Err(io::Error::other(
            "Start Find Files normally before requesting an administrator scan.",
        ));
    }
    let user = token_sid(process)?;
    let mut id = windows_sys::core::GUID::default();
    win::hresult(unsafe { CoCreateGuid(&mut id) })?;
    let identifier = format!(
        "{:08x}{:04x}{:04x}{:016x}",
        id.data1,
        id.data2,
        id.data3,
        u64::from_be_bytes(id.data4)
    );
    let name = pipe_name(&identifier);
    let pipe = create_pipe(&name, &user)?;
    // SAFETY: GetCurrentProcessId returns the running process identifier.
    let owner_pid = unsafe { GetCurrentProcessId() };
    let arguments = wide(format!("--admin-scan {identifier} {owner_pid}"));
    let executable = wide(std::env::current_exe()?);
    let child = launch(&executable, &arguments)?;
    let pipe_handle = pipe.as_raw_handle();
    // SAFETY: The pipe and child handles remain valid while this function polls them.
    let child_id = unsafe { GetProcessId(child.as_raw_handle()) };
    if child_id == 0 {
        return Err(io::Error::last_os_error());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if !alive.load(Ordering::Acquire) {
            return Ok(());
        }
        if unsafe { ConnectNamedPipe(pipe_handle, null_mut()) } != 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code) if code == ERROR_PIPE_CONNECTED as i32 => break,
            Some(code) if code == ERROR_PIPE_LISTENING as i32 => {}
            _ => return Err(error),
        }
        if Instant::now() >= deadline
            || unsafe { WaitForSingleObject(child.as_raw_handle(), 0) } == WAIT_OBJECT_0
        {
            return Err(io::Error::other(
                "Administrator scan requires approval under the signed-in Windows account.",
            ));
        }
        thread::sleep(Duration::from_millis(40));
    }
    let mut client_id = 0;
    win::check(unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut client_id) })?;
    if child_id != client_id {
        return Err(io::Error::other(
            "Administrator scan could not verify its process connection.",
        ));
    }
    let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
    win::check(unsafe { SetNamedPipeHandleState(pipe_handle, &mode, null(), null()) })?;
    let mut connection = File::from(pipe);
    connection.write_all(&(exclusions.len() as u32).to_le_bytes())?;
    for path in exclusions {
        write_wide(&mut connection, path.as_os_str())?;
    }
    connection.flush()?;
    let _ = events.send(Update::Scanning);
    let mut input = BufReader::new(CancelableReader {
        pipe: connection,
        alive,
    });
    let mut batch = Vec::with_capacity(512);
    let mut last_publish = Instant::now();
    loop {
        let mut flag = [0; 1];
        input.read_exact(&mut flag)?;
        match flag[0] {
            0 | 1 => {
                let path = PathBuf::from(read_wide(&mut input)?);
                batch.push((path, flag[0] == 1));
                if batch.len() >= 512 || last_publish.elapsed() > Duration::from_millis(250) {
                    catalog.add_admin(
                        alive,
                        std::mem::replace(&mut batch, Vec::with_capacity(512)),
                    );
                    last_publish = Instant::now();
                }
            }
            2 => {
                let skipped = read_u32(&mut input)?;
                catalog.add_admin(alive, batch);
                let _ = events.send(Update::Ready(skipped));
                return Ok(());
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid scan record",
                ));
            }
        }
    }
}

struct CancelableReader<'a> {
    pipe: File,
    alive: &'a AtomicBool,
}

impl Read for CancelableReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.alive.load(Ordering::Acquire) {
            let mut waiting = 0;
            // SAFETY: Only this thread reads this pipe handle. The number reported is
            // available for a nonblocking-sized read and the count output is writable.
            win::check(unsafe {
                PeekNamedPipe(
                    self.pipe.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut waiting,
                    null_mut(),
                )
            })?;
            if waiting != 0 {
                let length = buffer.len().min(waiting as usize);
                return self.pipe.read(&mut buffer[..length]);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(0)
    }
}

fn pipe_name(identifier: &str) -> Vec<u16> {
    wide(format!(r"\\.\pipe\FindFiles-{identifier}"))
}

fn create_pipe(name: &[u16], user: &str) -> io::Result<OwnedHandle> {
    let sddl = wide(format!("D:P(A;;GA;;;{user})"));
    let mut descriptor = null_mut();
    // SAFETY: The SDDL string and security attributes live through creation. The allocated
    // descriptor is freed exactly once and a valid kernel handle transfers to OwnedHandle.
    unsafe {
        win::check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65_536,
            65_536,
            0,
            &attributes,
        );
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        if pipe == INVALID_HANDLE_VALUE {
            Err(error)
        } else {
            Ok(OwnedHandle::from_raw_handle(pipe))
        }
    }
}

fn launch(executable: &[u16], arguments: &[u16]) -> io::Result<OwnedHandle> {
    let verb = wide("runas");
    // SAFETY: All strings outlive the synchronous call. The process handle is owned by
    // the caller only when SEE_MASK_NOCLOSEPROCESS succeeds.
    unsafe {
        win::hresult(CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32))?;
        let mut request: SHELLEXECUTEINFOW = std::mem::zeroed();
        request.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        request.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        request.lpVerb = verb.as_ptr();
        request.lpFile = executable.as_ptr();
        request.lpParameters = arguments.as_ptr();
        request.nShow = SW_HIDE;
        let started = win::check(ShellExecuteExW(&mut request));
        CoUninitialize();
        started?;
        if request.hProcess.is_null() {
            return Err(io::Error::other(
                "Windows did not start the administrator scanner.",
            ));
        }
        Ok(OwnedHandle::from_raw_handle(request.hProcess))
    }
}

fn process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: The passed process is live and the writable slot receives an owned token.
    win::check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

pub(crate) fn integrity_elevated(process: HANDLE) -> io::Result<bool> {
    let token = process_token(process)?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut bytes = 0;
    // SAFETY: The buffer is a correctly aligned TOKEN_ELEVATION value.
    win::check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        )
    })?;
    Ok(elevation.TokenIsElevated != 0)
}

fn token_sid(process: HANDLE) -> io::Result<String> {
    let token = process_token(process)?;
    let mut bytes = 0;
    // SAFETY: The first request obtains the length. The second uses an aligned buffer of
    // that size, and the returned SID pointer is used only while the buffer is live.
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut data = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        win::check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        ))?;
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        let mut sid = null_mut();
        win::check(ConvertSidToStringSidW(user.User.Sid, &mut sid))?;
        let length = (0..).take_while(|&offset| *sid.add(offset) != 0).count();
        let result = from_wide(std::slice::from_raw_parts(sid, length))
            .to_string_lossy()
            .into_owned();
        LocalFree(sid.cast::<c_void>());
        Ok(result)
    }
}

pub(crate) fn worker(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid scan session");
    let identifier = args
        .next()
        .and_then(|text| text.into_string().ok())
        .ok_or_else(invalid)?;
    let parent = args
        .next()
        .and_then(|text| text.into_string().ok())
        .and_then(|text| text.parse::<u32>().ok())
        .ok_or_else(invalid)?;
    if args.next().is_some()
        || identifier.len() != 32
        || !identifier.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    // SAFETY: The current process pseudo-handle and parent process handle are used only for
    // token identity checks. The opened process handle transfers to OwnedHandle.
    let current = unsafe { GetCurrentProcess() };
    if !integrity_elevated(current)? {
        return Err(invalid());
    }
    let parent_process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, parent) };
    if parent_process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let parent_process = unsafe { OwnedHandle::from_raw_handle(parent_process) };
    if token_sid(current)? != token_sid(parent_process.as_raw_handle())?
        || integrity_elevated(parent_process.as_raw_handle())?
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Administrator search requires signing into a Windows administrator account (UAC elevation under a different account is not supported).",
        ));
    }
    let name = from_wide(&pipe_name(&identifier));
    let mut pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name)?;
    let mut server = 0;
    // SAFETY: The connected pipe belongs to this function and its PID output is writable.
    win::check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) })?;
    if server != parent {
        return Err(invalid());
    }
    let count = read_u32(&mut pipe)?;
    // The UI appends its own data directory to the user exclusions.
    if count as usize > crate::storage::MAX_EXCLUSIONS + 1 {
        return Err(invalid());
    }
    let mut paths = Vec::new();
    for _ in 0..count {
        paths.push(read_wide(&mut pipe)?.into());
    }
    let exclusions = Exclusions::new(paths);
    let roots = win::local_roots();
    let mut skipped = 0;
    let mut output = BufWriter::new(pipe);
    let broken = std::cell::Cell::new(false);
    for root in &roots {
        if exclusions.contains(&root.path) {
            continue;
        }
        skipped += walk(
            &root.path,
            &exclusions,
            &roots,
            || broken.get(),
            |batch| {
                for (path, directory) in batch {
                    if output
                        .write_all(&[u8::from(directory)])
                        .and_then(|()| write_wide(&mut output, path.as_os_str()))
                        .is_err()
                    {
                        broken.set(true);
                        return;
                    }
                }
                if output.flush().is_err() {
                    broken.set(true);
                }
            },
        )
        .total;
        if broken.get() {
            return Ok(());
        }
    }
    output.write_all(&[2])?;
    output.write_all(&(skipped as u32).to_le_bytes())?;
    output.flush()
}
