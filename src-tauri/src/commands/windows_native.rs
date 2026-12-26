//! Native Windows lookups that replace hidden PowerShell helpers.
//!
//! Endpoint protection tools watch for background processes that start hidden
//! PowerShell, and the process badge used to start one every few seconds.
//! Every caller keeps its PowerShell path as a fallback for failures here. The
//! one exception is a shell launch that timed out: it may still complete, so
//! callers do not start a second launch for it.

use std::collections::{HashMap, HashSet};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// A process with the fields the previous `Win32_Process` query returned.
pub(crate) struct NativeProcess {
    pub(crate) name: String,
    pub(crate) process_id: u32,
    pub(crate) parent_process_id: u32,
    pub(crate) command_line: String,
    pub(crate) executable_path: String,
    pub(crate) main_window_title: String,
}

/// Lists processes whose image name matches one of `names` (case-insensitive),
/// like `Win32_Process` filtered by `Name`, with `Get-Process`'s main window title.
///
/// Fails when a matching process is open but unreadable, or when either
/// enumeration stops early, so callers decide with WMI instead of a partial list.
pub(crate) fn processes_named(names: &[&str]) -> std::io::Result<Vec<NativeProcess>> {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }

    let mut entries = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while found {
        let name = from_wide(&entry.szExeFile);
        if names.iter().any(|wanted| name.eq_ignore_ascii_case(wanted)) {
            entries.push((name, entry.th32ProcessID));
        }
        found = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // Read right after the call that ended the walk: only the normal end of the
    // list means every process was seen.
    let end = std::io::Error::last_os_error();
    unsafe { CloseHandle(snapshot) };
    if end.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(end);
    }

    // Handles stay open until the titles are read, so no PID below can be
    // reused by another process in the meantime.
    let mut handles = Vec::new();
    let mut processes = Vec::new();
    for (name, process_id) in entries {
        let Some((handle, details)) = process_details(process_id, &name)? else {
            continue;
        };
        handles.push(handle);
        processes.push(NativeProcess {
            name,
            process_id,
            parent_process_id: details.parent_process_id,
            command_line: details.command_line,
            executable_path: details.executable_path,
            main_window_title: String::new(),
        });
    }

    let mut titles = main_window_titles(processes.iter().map(|p| p.process_id).collect())?;
    for process in &mut processes {
        if let Some(title) = titles.remove(&process.process_id) {
            process.main_window_title = title;
        }
    }
    drop(handles);

    Ok(processes)
}

struct ProcessDetails {
    parent_process_id: u32,
    command_line: String,
    executable_path: String,
}

/// Opens the process the snapshot listed as `snapshot_name` and reads every
/// field from that handle, so they all describe the same process instance.
///
/// - `Ok(None)`: that process is gone. It exited after the snapshot, or its PID
///   now belongs to a different program; WMI would not list it either way.
/// - `Err`: the process cannot be opened (including access denied) or read.
///   Without these fields a packaged Codex window cannot be recognised, so the
///   caller must let WMI decide rather than act on a partial list.
fn process_details(
    process_id: u32,
    snapshot_name: &str,
) -> std::io::Result<Option<(OwnedHandle, ProcessDetails)>> {
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

    let Some(handle) = open_process(process_id) else {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(code) if code == ERROR_INVALID_PARAMETER as i32 => Ok(None),
            _ => Err(error),
        };
    };
    let raw = handle.as_raw_handle();

    if has_exited(raw) {
        return Ok(None);
    }
    let (Some(parent_process_id), Some(command_line), Some(executable_path)) =
        (parent_process_id(raw), command_line(raw), image_path(raw))
    else {
        return Err(std::io::Error::other(format!(
            "could not read the details of process {process_id}"
        )));
    };
    // A reused PID would carry another program's details under a Codex name.
    if !image_file_name_is(&executable_path, snapshot_name) {
        return Ok(None);
    }
    Ok(Some((
        handle,
        ProcessDetails {
            parent_process_id,
            command_line,
            executable_path,
        },
    )))
}

pub(super) fn process_exists(pid: u32) -> bool {
    use std::os::windows::io::AsRawHandle;
    match open_process(pid) {
        Some(handle) => !has_exited(handle.as_raw_handle()),
        None => std::io::Error::last_os_error().raw_os_error() != Some(87),
    }
}

#[cfg(not(test))]
pub(super) fn recently_started(pid: u32) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    let Some(handle) = open_process(pid) else {
        return false;
    };
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return false;
    }
    let ticks = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
    let seconds = (ticks / 10_000_000).saturating_sub(11_644_473_600);
    chrono::Utc::now().timestamp().abs_diff(seconds as i64) < 20
}

fn open_process(process_id: u32) -> Option<OwnedHandle> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Parent PID as WMI reports it (`InheritedFromUniqueProcessId`).
fn parent_process_id(handle: HANDLE) -> Option<u32> {
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    use windows_sys::Win32::System::Threading::PROCESS_BASIC_INFORMATION;

    let mut info: PROCESS_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let mut returned = 0_u32;
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessBasicInformation,
            (&mut info as *mut PROCESS_BASIC_INFORMATION).cast(),
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            &mut returned,
        )
    };
    (status >= 0).then_some(info.InheritedFromUniqueProcessId as u32)
}

fn image_file_name_is(path: &str, name: &str) -> bool {
    path.rsplit(['\\', '/'])
        .next()
        .is_some_and(|file_name| file_name.eq_ignore_ascii_case(name))
}

fn has_exited(handle: HANDLE) -> bool {
    use windows_sys::Win32::System::Threading::GetExitCodeProcess;

    const STILL_ACTIVE: u32 = 259;
    let mut code = 0_u32;
    unsafe { GetExitCodeProcess(handle, &mut code) != 0 && code != STILL_ACTIVE }
}

pub(super) fn image_path(handle: HANDLE) -> Option<String> {
    use windows_sys::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};

    let mut buffer = vec![0_u16; 32_768];
    let mut length = buffer.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut length)
    };
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..length as usize]))
}

/// Reads the command line through `ProcessCommandLineInformation` (Windows 8.1+).
/// It is the same PEB string WMI reports, and needs only limited query access,
/// not memory reads of the target process.
fn command_line(handle: HANDLE) -> Option<String> {
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
    use windows_sys::Win32::Foundation::UNICODE_STRING;

    const PROCESS_COMMAND_LINE_INFORMATION: PROCESSINFOCLASS = 60;
    let header = std::mem::size_of::<UNICODE_STRING>();

    let mut needed = 0_u32;
    unsafe {
        NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if (needed as usize) < header {
        return None;
    }

    // usize elements keep the UNICODE_STRING header aligned.
    let mut buffer = vec![0_usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    let size = buffer.len() * std::mem::size_of::<usize>();
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            buffer.as_mut_ptr().cast(),
            size as u32,
            &mut needed,
        )
    };
    if status < 0 {
        return None;
    }

    let text = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
    let length = usize::from(text.Length);
    if length == 0 {
        return Some(String::new());
    }
    // Only trust a whole, aligned UTF-16 string inside the bytes the call wrote.
    let written = (needed as usize).min(size);
    let offset = (text.Buffer as usize).checked_sub(buffer.as_ptr() as usize)?;
    let end = offset.checked_add(length)?;
    if offset < header || end > written || offset % 2 != 0 || length % 2 != 0 {
        return None;
    }
    let units = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
            length / 2,
        )
    };
    Some(String::from_utf16_lossy(units))
}

struct WindowTitleSearch {
    process_ids: HashSet<u32>,
    titles: HashMap<u32, String>,
}

fn main_window_titles(process_ids: HashSet<u32>) -> std::io::Result<HashMap<u32, String>> {
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;

    let mut search = WindowTitleSearch {
        process_ids,
        titles: HashMap::new(),
    };
    if !search.process_ids.is_empty() {
        // The callback never stops early, so zero means the walk failed.
        let ok = unsafe {
            EnumWindows(
                Some(collect_main_window_title),
                &mut search as *mut WindowTitleSearch as LPARAM,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(search.titles)
}

/// Same rule as .NET's `Process.MainWindowTitle`: the first visible top-level
/// window without an owner. Returns nonzero to keep enumerating.
unsafe extern "system" fn collect_main_window_title(window: HWND, search: LPARAM) -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER,
    };

    let search = &mut *(search as *mut WindowTitleSearch);
    let mut process_id = 0_u32;
    GetWindowThreadProcessId(window, &mut process_id);
    if search.process_ids.contains(&process_id)
        && !search.titles.contains_key(&process_id)
        && GetWindow(window, GW_OWNER).is_null()
        && IsWindowVisible(window) != 0
    {
        search.titles.insert(process_id, window_text(window));
    }
    1
}

/// Tell the apps' windows that Windows is closing them, the way an installer or
/// a restart does, so that they quit as they do from their own menu.
pub(crate) fn end_session(process_ids: &[u32]) {
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;

    let process_ids: HashSet<u32> = process_ids.iter().copied().collect();
    unsafe {
        EnumWindows(
            Some(end_window_session),
            &process_ids as *const HashSet<u32> as LPARAM,
        );
    }
}

unsafe extern "system" fn end_window_session(window: HWND, process_ids: LPARAM) -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_ENDSESSION,
    };
    const ENDSESSION_CLOSEAPP: LPARAM = 1;

    let process_ids = &*(process_ids as *const HashSet<u32>);
    let mut process_id = 0_u32;
    GetWindowThreadProcessId(window, &mut process_id);
    if process_ids.contains(&process_id) {
        SendMessageTimeoutW(
            window,
            WM_ENDSESSION,
            1,
            ENDSESSION_CLOSEAPP,
            SMTO_ABORTIFHUNG,
            2000,
            std::ptr::null_mut(),
        );
    }
    1
}

fn window_text(window: HWND) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};

    let length = unsafe { GetWindowTextLengthW(window) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0_u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..copied.max(0) as usize])
}

fn from_wide(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

/// AppUserModelID (`Family!AppId`) of a running packaged process, as Windows
/// recorded it at activation. `None` for unpackaged or exited processes, or
/// when the PID no longer runs `executable`.
pub(crate) fn process_app_user_model_id(process_id: u32, executable: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;

    let handle = open_process(process_id)?;
    let raw = handle.as_raw_handle();
    // The PID was captured earlier; make sure it is still the same program.
    if has_exited(raw) || !image_path(raw)?.eq_ignore_ascii_case(executable) {
        return None;
    }
    // APPLICATION_USER_MODEL_ID_MAX_LENGTH is 130 characters including the terminator.
    let mut buffer = vec![0_u16; 256];
    let mut length = buffer.len() as u32;
    let status = unsafe { GetApplicationUserModelId(raw, &mut length, buffer.as_mut_ptr()) };
    (status == ERROR_SUCCESS).then(|| from_wide(&buffer))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellOpen {
    Opened,
    /// The shell refused the target; a fallback launcher may try instead.
    Failed,
    /// The call is still running and may yet open the target, so callers must
    /// not start a second launch.
    TimedOut,
}

const SHELL_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// Opens a URL or `shell:` target through the shell, as `Start-Process` did.
pub(crate) fn shell_open(target: &str) -> ShellOpen {
    use std::sync::mpsc::RecvTimeoutError;

    let target: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let (sender, receiver) = std::sync::mpsc::channel();
    // Shell handlers expect a single-threaded COM apartment; give them a fresh thread.
    let spawned = std::thread::Builder::new().spawn(move || {
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SE_ERR_DDETIMEOUT,
            SHELLEXECUTEINFOW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let com = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as _,
            )
        };
        if com < 0 {
            // Nothing was launched, so the fallback may try.
            let _ = sender.send(ShellOpen::Failed);
            return;
        }
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        // NOASYNC: this thread exits right after the call. It does not make URI or
        // shell namespace activations synchronous; verify both on Windows.
        // FLAG_NO_UI: fail instead of showing an "open with" or error dialog.
        info.fMask = (SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI) as _;
        info.lpFile = target.as_ptr();
        info.nShow = SW_SHOWNORMAL as _;
        let result = if unsafe { ShellExecuteExW(&mut info) } != 0 {
            ShellOpen::Opened
        } else if info.hInstApp as usize == SE_ERR_DDETIMEOUT as usize {
            // The handler may still be starting; never launch a second time.
            ShellOpen::TimedOut
        } else {
            ShellOpen::Failed
        };
        unsafe { CoUninitialize() };
        let _ = sender.send(result);
    });
    if spawned.is_err() {
        return ShellOpen::Failed;
    }

    match receiver.recv_timeout(SHELL_OPEN_TIMEOUT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => ShellOpen::Failed,
        Err(RecvTimeoutError::Timeout) => ShellOpen::TimedOut,
    }
}
