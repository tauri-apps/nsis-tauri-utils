#![cfg_attr(target_os = "windows", no_std)]
use nsis_plugin::{nsis_fn, Nsis, Result};
// The Windows test harness supplies std's panic handler and allocator.
#[cfg(not(test))]
nsis_plugin::nsis_plugin!();

/* start-marker */
extern crate alloc;

use alloc::{borrow::ToOwned, string::String, vec, vec::Vec};
use core::{ffi::c_void, mem, ops::Deref, ops::DerefMut, ptr};

use windows_sys::{
    core::PCWSTR,
    w,
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED,
            ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_NOT_ALL_ASSIGNED, FALSE,
            FILETIME, HANDLE, INVALID_HANDLE_VALUE, LUID, MAX_PATH, TRUE,
        },
        Globalization::{CompareStringOrdinal, CSTR_EQUAL},
        Security::{
            AdjustTokenPrivileges, DuplicateTokenEx, EqualSid, GetTokenInformation,
            LookupPrivilegeValueW, SecurityAnonymous, TokenElevation, TokenPrimary, TokenUser,
            LUID_AND_ATTRIBUTES, SE_IMPERSONATE_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_DEFAULT,
            TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
            TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            RestartManager::{
                RmEndSession, RmGetList, RmRebootReasonPermissionDenied, RmRegisterResources,
                RmShutdown, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RM_UNIQUE_PROCESS,
            },
            Threading::{
                CreateProcessWithTokenW, GetCurrentProcess, GetCurrentProcessId, GetProcessTimes,
                OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, TerminateProcess,
                PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_TERMINATE, STARTUPINFOW,
            },
        },
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_SHOW},
        },
    },
};

nsis_fn! {
    /// Test if there is a running process with the given name, skipping processes with the host's pid. The input and process names are case-insensitive.
    ///
    /// This function takes 1 string on the stack as the parameter:
    ///
    /// - $1: name
    fn FindProcess(nsis: &mut Nsis) -> Result<()> {
        let name = nsis.stack.pop()?;

        if !get_processes(&name).is_empty() {
            nsis.stack.push_int(0)
        } else {
            nsis.stack.push_int(1)
        }
    }
}

nsis_fn! {
    /// Test if there is a running process with the given name that belongs to the current user, skipping processes with the host's pid. The input and process names are case-insensitive.
    ///
    /// This function takes 1 string on the stack as the parameter:
    ///
    /// - $1: name
    fn FindProcessCurrentUser(nsis: &mut Nsis) -> Result<()> {
        let name = nsis.stack.pop()?;

        let processes = get_processes(&name);

        if let Some(user_sid) = unsafe { get_sid(GetCurrentProcessId()) } {
            if processes
                .into_iter()
                .any(|pid| unsafe { belongs_to_user(&user_sid, pid) })
            {
                nsis.stack.push_int(0)
            } else {
                nsis.stack.push_int(1)
            }
        // Fall back to perMachine checks if we can't get current user id
        } else if processes.is_empty() {
            nsis.stack.push_int(1)
        } else {
            nsis.stack.push_int(0)
        }
    }
}

nsis_fn! {
    /// Kill all running process with the given name, skipping processes with the host's pid. The input and process names are case-insensitive.
    ///
    /// Returns:
    ///
    /// - 0: When one or more processes matching the name were found and killed successfully
    /// - 1: When one or more processes matching the name were found but not all were killed successfully
    /// - 2: When no processes matching the name were found
    ///
    /// This function takes 1 string on the stack as the parameter:
    ///
    /// - $1: name
    fn KillProcess(nsis: &mut Nsis) -> Result<()> {
        let name = nsis.stack.pop()?;

        let processes = get_processes(&name);

        if processes.is_empty() {
            return nsis.stack.push_int(2);
        }

        if processes.into_iter().all(kill) {
            nsis.stack.push_int(0)
        } else {
            nsis.stack.push_int(1)
        }
    }
}

nsis_fn! {
    /// Kill all running process with the given name that belong to the current user, skipping processes with the host's pid. The input and process names are case-insensitive.
    ///
    /// Returns:
    ///
    /// - 0: When one or more processes matching the name were found and killed successfully
    /// - 1: When one or more processes matching the name were found but not all were killed successfully
    /// - 2: When no processes matching the name were found
    ///
    /// This function takes 1 string on the stack as the parameter:
    ///
    /// - $1: name
    fn KillProcessCurrentUser(nsis: &mut Nsis) -> Result<()> {
        let name = nsis.stack.pop()?;

        let processes = get_processes(&name);

        if processes.is_empty() {
            return nsis.stack.push_int(2);
        }

        let success = if let Some(user_sid) = unsafe { get_sid(GetCurrentProcessId()) } {
            processes
                .into_iter()
                .filter(|pid| unsafe { belongs_to_user(&user_sid, *pid) })
                .all(kill)
        } else {
            processes.into_iter().all(kill)
        };

        if success {
            nsis.stack.push_int(0)
        } else {
            nsis.stack.push_int(1)
        }
    }
}

nsis_fn! {
    /// Test if there is a running process with the given file path, skipping processes with the host's pid or can't be queried.
    /// The input and process names are case-insensitive.
    ///
    /// This function takes 1 string on the stack as the parameter:
    ///
    /// - $1: file_path
    ///
    /// Pushes 1 int on the stack as return value:
    ///
    /// - $1:
    ///   - `0` if there're running processes matching the path
    ///   - `1` if no running processes matched with the path
    fn FindProcessByFilePath(nsis: &mut Nsis) -> Result<()> {
        let file_path = nsis.stack.pop()?;

        if get_running_processes(&file_path).is_ok_and(|processes| !processes.is_empty()) {
            nsis.stack.push_int(0)
        } else {
            nsis.stack.push_int(1)
        }
    }
}

nsis_fn! {
    /// Ask Restart Manager to gracefully shut down all processes matching the
    /// same absolute executable path used by FindProcessByFilePath.
    ///
    /// Pops the path and pushes a single status code:
    /// - 0: Shutdown succeeded.
    /// - 1: Invalid input or Restart Manager failure.
    /// - 2: Insufficient privileges to shut down one or more processes.
    fn ShutdownApp(nsis: &mut Nsis) -> Result<()> {
        let path = nsis.stack.pop()?;
        let status = match get_running_processes(&path) {
            Ok(processes) if processes.is_empty() => 0,
            Ok(processes) => match shutdown_processes(&processes) {
                Ok(_) => 0,
                Err(error) => match error {
                    ShutdownError::RestartManagerError => 1,
                    ShutdownError::PermissionDenied => 2,
                },
            },
            Err(_) => 1,
        };
        nsis.stack.push_int(status)
    }
}

nsis_fn! {
    /// Run program as unelevated user
    ///
    /// This function takes 2 strings on the stack as parameters:
    ///
    /// - $1: program
    /// - $2: arguments
    fn RunAsUser(nsis: &mut Nsis) -> Result<()> {
        let program = nsis.stack.pop()?;
        let arguments = nsis.stack.pop()?;
        if unsafe { run_as_user(&program, &arguments) } {
            nsis.stack.push_int(0)
        } else {
            nsis.stack.push_int(1)
        }
    }
}

unsafe fn belongs_to_user(user_sid: &OwnedSid, pid: u32) -> bool {
    let p_sid = get_sid(pid);
    // Trying to get the sid of a process of another user will give us an "Access Denied" error.
    // TODO: Consider checking for HRESULT(0x80070005) if we want to return true for other errors to try and kill those processes later.
    p_sid
        .map(|p_sid| EqualSid(user_sid.sid, p_sid.sid) != FALSE)
        .unwrap_or_default()
}

fn kill(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            let error = GetLastError();
            // ERROR_INVALID_PARAMETER will occur if the process is already terminated
            return error == ERROR_INVALID_PARAMETER;
        }

        let handle = OwnedHandle::new(handle);
        if TerminateProcess(*handle, 1) == FALSE {
            let error = GetLastError();
            // ERROR_ACCESS_DENIED will occur if the process is terminated
            // between OpenProcess and TerminateProcess.
            // If current process lacks permission to terminate process,
            // `OpenProcess` would fail with ERROR_ACCESS_DENIED instead.
            return error == ERROR_ACCESS_DENIED;
        }
        true
    }
}

struct OwnedSid {
    // TOKEN_USER's SID points into this allocation, which must outlive comparisons.
    _token_info: Vec<u8>,
    sid: *mut c_void,
}

// Get the SID of a process and keep its backing buffer alive. Returns None on error.
unsafe fn get_sid(pid: u32) -> Option<OwnedSid> {
    let handle = OwnedHandle::new(OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid));
    if handle.is_invalid() {
        return None;
    }

    let mut token_handle = OwnedHandle::new(ptr::null_mut());
    if OpenProcessToken(*handle, TOKEN_QUERY, &mut *token_handle) == FALSE {
        return None;
    }

    let mut info_length = 0;
    GetTokenInformation(
        *token_handle,
        TokenUser,
        ptr::null_mut(),
        0,
        &mut info_length,
    );
    // GetTokenInformation always returns 0 for the first call so we check if it still gave us the buffer length
    if info_length == 0 {
        return None;
    }

    let mut buffer = vec![0u8; info_length as usize];
    let info = buffer.as_mut_ptr() as *mut TOKEN_USER;
    if GetTokenInformation(
        *token_handle,
        TokenUser,
        info as *mut c_void,
        info_length,
        &mut info_length,
    ) == FALSE
    {
        None
    } else {
        Some(OwnedSid {
            sid: (*info).User.Sid,
            _token_info: buffer,
        })
    }
}

fn get_processes(name: &str) -> Vec<u32> {
    let mut processes = Vec::new();

    unsafe {
        let snapshot = OwnedHandle::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
        if snapshot.is_invalid() {
            return processes;
        }
        let current_pid = GetCurrentProcessId();
        let mut entry = PROCESSENTRY32W {
            dwSize: mem::size_of::<PROCESSENTRY32W>() as u32,
            ..mem::zeroed()
        };
        let mut more = Process32FirstW(*snapshot, &mut entry);
        while more != FALSE {
            if entry.th32ProcessID != current_pid
                && decode_utf16_lossy(&entry.szExeFile).eq_ignore_ascii_case(name)
            {
                processes.push(entry.th32ProcessID);
            }
            more = Process32NextW(*snapshot, &mut entry);
        }
    }

    processes
}

const MAX_PROCESS_PATH_LENGTH: usize = 32_768;

// Reference implementation: https://github.com/microsoft/inno-updater/blob/c2d70d5a6271ba0abda54bb8f759370d82c9a901/src/process.rs#L245
unsafe fn query_process_path(process: HANDLE, buffer: &mut Vec<u16>) -> Option<&[u16]> {
    if buffer.is_empty() {
        buffer.resize(MAX_PATH as usize, 0);
    }
    loop {
        let mut len = buffer.len() as u32;
        if QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len) != FALSE {
            return buffer.get(..len as usize);
        }
        if GetLastError() != ERROR_INSUFFICIENT_BUFFER || buffer.len() >= MAX_PROCESS_PATH_LENGTH {
            return None;
        }
        let size = (buffer.len() * 2).min(MAX_PROCESS_PATH_LENGTH);
        buffer.reserve_exact(size - buffer.len());
        buffer.resize(size, 0);
    }
}

fn equal_name(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, TRUE)
                == CSTR_EQUAL
        }
}

/// Collect all running processes with the executable path, ignore processes we can't query
fn get_running_processes(path: &str) -> core::result::Result<Vec<RM_UNIQUE_PROCESS>, u32> {
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    if name.is_empty() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    // Note: `path` is not null-terminated
    let path: Vec<_> = path.encode_utf16().collect();
    let mut buffer = Vec::new();
    // A process may exit or deny access. Keep scanning for other instances.
    let instances = get_processes(name)
        .into_iter()
        .filter_map(|pid| unsafe {
            let process =
                OwnedHandle::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid));
            if process.is_invalid() {
                return None;
            }
            let process_path = query_process_path(*process, &mut buffer)?;
            // QueryFullProcessImageNameW excludes the trailing NUL from its length.
            if !equal_name(process_path, &path) {
                return None;
            }

            let mut app = RM_UNIQUE_PROCESS {
                dwProcessId: pid,
                ProcessStartTime: FILETIME::default(),
            };
            let (mut exit, mut kernel, mut user) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            if GetProcessTimes(
                *process,
                &mut app.ProcessStartTime,
                &mut exit,
                &mut kernel,
                &mut user,
            ) == FALSE
            {
                return None;
            }

            Some(app)
        })
        .collect();
    Ok(instances)
}

// Only called after shutdown fails. The session contains just the registered apps.
fn reboot_reasons(session: u32, process_count: usize) -> u32 {
    let mut apps = vec![RM_PROCESS_INFO::default(); process_count];
    let mut count = apps.len() as u32;
    let mut needed = 0;
    let mut reasons = 0;
    let error = unsafe {
        RmGetList(
            session,
            &mut needed,
            &mut count,
            apps.as_mut_ptr(),
            &mut reasons,
        )
    };
    if error == 0 {
        reasons
    } else {
        0
    }
}

enum ShutdownError {
    RestartManagerError,
    PermissionDenied,
}

fn shutdown_processes(processes: &[RM_UNIQUE_PROCESS]) -> core::result::Result<(), ShutdownError> {
    let mut session = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
            return Err(ShutdownError::RestartManagerError);
        }
        if RmRegisterResources(
            session,
            0,
            ptr::null(),
            processes.len() as u32,
            processes.as_ptr(),
            0,
            ptr::null(),
        ) != 0
        {
            RmEndSession(session);
            return Err(ShutdownError::RestartManagerError);
        }
        let result = match RmShutdown(session, 0, None) {
            0 => Ok(()),
            _ if reboot_reasons(session, processes.len())
                & RmRebootReasonPermissionDenied as u32
                != 0 =>
            {
                Err(ShutdownError::PermissionDenied)
            }
            _ => Err(ShutdownError::RestartManagerError),
        };
        RmEndSession(session);
        result
    }
}

unsafe fn is_elevated(process: HANDLE) -> bool {
    let mut token_handle: HANDLE = ptr::null_mut();

    if OpenProcessToken(process, TOKEN_QUERY, &mut token_handle) == FALSE {
        return false;
    }

    let _token = OwnedHandle::new(token_handle);

    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size: u32 = 0;

    let result = GetTokenInformation(
        token_handle,
        TokenElevation,
        &mut elevation as *mut _ as *mut _,
        mem::size_of::<TOKEN_ELEVATION>() as u32,
        &mut size,
    );
    result != FALSE && elevation.TokenIsElevated != 0
}

unsafe fn set_privilege(process: HANDLE, privilege: PCWSTR, enable: bool) -> Option<bool> {
    let mut token: HANDLE = ptr::null_mut();
    if OpenProcessToken(process, TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES, &mut token) == FALSE {
        return None;
    }
    let token = OwnedHandle::new(token);

    let mut luid = LUID::default();
    if LookupPrivilegeValueW(ptr::null(), privilege, &mut luid) == FALSE {
        return None;
    }

    let token_privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: if enable { SE_PRIVILEGE_ENABLED } else { 0 },
        }],
    };

    let mut previous_state = TOKEN_PRIVILEGES::default();
    let mut return_length = 0;
    let result = AdjustTokenPrivileges(
        *token,
        FALSE,
        &token_privileges,
        mem::size_of::<TOKEN_PRIVILEGES>() as u32,
        &mut previous_state,
        &mut return_length,
    );
    if result == FALSE || GetLastError() == ERROR_NOT_ALL_ASSIGNED {
        return None;
    }

    if previous_state.PrivilegeCount == 1 {
        let was_enabled = (previous_state.Privileges[0].Attributes & SE_PRIVILEGE_ENABLED) != 0;
        Some(was_enabled)
    } else {
        Some(enable)
    }
}

/// Return true if success
///
/// Ported from https://source.chromium.org/chromium/chromium/src/+/main:base/win/elevation_util.cc;drc=36e1c43ace542988d624bd1bc0813c184482d2ab;l=69
/// Based on https://learn.microsoft.com/en-us/archive/blogs/aaron_margosis/faq-how-do-i-start-a-program-as-the-desktop-user-from-an-elevated-app
unsafe fn run_as_user(program: &str, arguments: &str) -> bool {
    let current_process = GetCurrentProcess();
    if !is_elevated(current_process) {
        // Launch directly if no admin access
        return shell_execute(&encode_utf16(program), arguments);
    }

    let hwnd = GetShellWindow();
    if hwnd.is_null() {
        return false;
    }

    let mut process_id = 0;
    if GetWindowThreadProcessId(hwnd, &mut process_id) == FALSE as u32 {
        return false;
    }

    let process = OwnedHandle::new(OpenProcess(
        PROCESS_QUERY_LIMITED_INFORMATION,
        FALSE,
        process_id,
    ));
    if process.is_invalid() {
        return false;
    }

    let privilege = SE_IMPERSONATE_NAME;
    let Some(enabled_previously) = set_privilege(current_process, privilege, true) else {
        return false;
    };
    let _impersonate_guard = RevertPrivilegeOnDrop {
        process: current_process,
        privilege,
        previous_state: enabled_previously,
    };

    let mut handle_token: HANDLE = ptr::null_mut();
    if OpenProcessToken(*process, TOKEN_QUERY | TOKEN_DUPLICATE, &mut handle_token) == FALSE {
        return false;
    }
    let handle_token = OwnedHandle::new(handle_token);

    let mut handle_new_token: HANDLE = ptr::null_mut();
    if DuplicateTokenEx(
        *handle_token,
        TOKEN_QUERY
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_DUPLICATE
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID,
        ptr::null(),
        SecurityAnonymous,
        TokenPrimary,
        &mut handle_new_token,
    ) == FALSE
    {
        return false;
    }
    let handle_new_token = OwnedHandle::new(handle_new_token);

    let program_wide = encode_utf16(program);
    let mut command_line = "\"".to_owned() + program + "\"";
    if !arguments.is_empty() {
        command_line.push(' ');
        command_line.push_str(arguments);
    }
    let mut command_line_wide = encode_utf16(&command_line);

    let startup_info = STARTUPINFOW {
        cb: mem::size_of::<STARTUPINFOW>() as u32,
        ..mem::zeroed()
    };
    let mut process_info: PROCESS_INFORMATION = mem::zeroed();

    let success = CreateProcessWithTokenW(
        *handle_new_token,
        0,
        program_wide.as_ptr(),
        command_line_wide.as_mut_ptr(),
        0,
        ptr::null(),
        ptr::null(),
        &startup_info,
        &mut process_info,
    );

    if success != FALSE {
        CloseHandle(process_info.hProcess);
        CloseHandle(process_info.hThread);
        true
    } else if GetLastError() == ERROR_ELEVATION_REQUIRED {
        shell_execute(&program_wide, arguments)
    } else {
        false
    }
}

fn encode_utf16(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(core::iter::once(0)).collect()
}

fn decode_utf16_lossy(bytes: &[u16]) -> String {
    let bytes = bytes
        .iter()
        .position(|c| *c == 0)
        .map(|nul| &bytes[..nul])
        .unwrap_or(bytes);
    String::from_utf16_lossy(bytes)
}

fn shell_execute(program_wide: &[u16], arguments: &str) -> bool {
    let arguments_wide = encode_utf16(arguments);
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            w!("open"),
            program_wide.as_ptr(),
            arguments_wide.as_ptr(),
            ptr::null(),
            SW_SHOW,
        )
    };
    result as isize > 32
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    fn is_invalid(&self) -> bool {
        self.0.is_null() || self.0 == INVALID_HANDLE_VALUE
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.is_invalid() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

impl Deref for OwnedHandle {
    type Target = HANDLE;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for OwnedHandle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

struct RevertPrivilegeOnDrop {
    process: *mut c_void,
    privilege: *const u16,
    previous_state: bool,
}

impl Drop for RevertPrivilegeOnDrop {
    fn drop(&mut self) {
        unsafe {
            set_privilege(self.process, self.privilege, self.previous_state);
        };
    }
}

/* end-marker */

#[cfg(test)]
mod tests {

    use super::*;
    use nsis_plugin::testing::TestInstaller;

    #[test]
    fn process_path_grows_and_reuses_buffer() {
        let process = unsafe { GetCurrentProcess() };
        // Force a retry even when the test executable has a short path.
        let mut buffer = vec![0; 1];
        let path = unsafe { query_process_path(process, &mut buffer) }
            .unwrap()
            .to_vec();
        assert!(path.len() > 1);
        assert!(buffer.len() <= MAX_PROCESS_PATH_LENGTH);
        let allocation = buffer.as_ptr();
        assert_eq!(
            unsafe { query_process_path(process, &mut buffer) },
            Some(path.as_slice())
        );
        assert_eq!(buffer.as_ptr(), allocation);
    }

    #[test]
    fn process_path_skips_invalid_handle_without_growing() {
        let mut buffer = Vec::new();
        assert!(unsafe { query_process_path(ptr::null_mut(), &mut buffer) }.is_none());
        assert_eq!(buffer.len(), MAX_PATH as usize);
    }

    #[test]
    fn reject_empty_filename() {
        assert_eq!(
            get_running_processes("").err(),
            Some(ERROR_INVALID_PARAMETER)
        );
        assert_eq!(
            get_running_processes(r"C:\").err(),
            Some(ERROR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn shutdown_app_status() {
        let mut installer = TestInstaller::stock();
        for (path, expected) in [
            (r"C:\missing\nsis-process-test-missing.exe", "2"),
            (r"C:\", "1"),
        ] {
            installer.push("sentinel");
            installer.push(path);
            installer.call(ShutdownApp);
            assert_eq!(installer.pop().as_deref(), Some(expected));
            assert_eq!(installer.pop().as_deref(), Some("sentinel"));
            assert!(!installer.error());
        }
    }

    #[test]
    fn find_process() {
        let mut installer = TestInstaller::stock();
        installer.push("explorer.exe");
        installer.call(FindProcess);

        assert_eq!(installer.pop().as_deref(), Some("0"));
        assert!(!installer.error());
    }

    #[test]
    fn kill_process() {
        let mut installer = TestInstaller::stock();
        installer.push("something_that_doesnt_exist.exe");
        installer.call(KillProcess);

        assert_eq!(installer.pop().as_deref(), Some("2"));
        assert!(!installer.error());
    }

    #[test]
    fn spawn_cmd() {
        extern crate std;
        use alloc::string::ToString;

        let systemroot = std::env::var_os("SYSTEMROOT").expect("SYSTEMROOT must be set");
        let cmd = std::path::Path::new(&systemroot).join("System32/cmd.exe");

        let mut installer = TestInstaller::stock();
        installer.push("/c timeout 3");
        // The elevated launch API requires an executable path with its extension.
        installer.push(&cmd.display().to_string());
        installer.call(RunAsUser);

        assert_eq!(installer.pop().as_deref(), Some("0"));
        assert!(!installer.error());
    }

    #[test]
    fn spawn_with_spaces() {
        extern crate std;
        use alloc::format;
        use alloc::string::ToString;

        let current = std::env::current_dir().unwrap();

        let dir = current.join("dir space");
        std::fs::create_dir_all(&dir).unwrap();

        let systemroot = std::env::var("SYSTEMROOT").unwrap_or_else(|_| "C:\\Windows".to_owned());

        let cmd = format!("{systemroot}\\System32\\cmd.exe");
        let cmd_out = dir.join("cmdout.exe");

        std::fs::copy(cmd, &cmd_out).unwrap();

        let mut installer = TestInstaller::stock();
        installer.push("/c timeout 3");
        installer.push(&cmd_out.display().to_string());
        installer.call(RunAsUser);

        assert_eq!(installer.pop().as_deref(), Some("0"));
        assert!(!installer.error());

        let started = std::time::Instant::now();
        loop {
            match std::fs::remove_file(&cmd_out) {
                Ok(()) => break,
                Err(error)
                    if error.kind() == std::io::ErrorKind::PermissionDenied
                        && started.elapsed() < std::time::Duration::from_secs(30) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(error) => panic!("failed to remove {}: {error}", cmd_out.display()),
            }
        }
    }
}
