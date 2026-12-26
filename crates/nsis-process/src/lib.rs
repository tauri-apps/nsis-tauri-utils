#![cfg_attr(target_os = "windows", no_std)]
use nsis_plugin::{nsis_fn, Nsis, Result};
// The Windows test harness supplies std's panic handler and allocator.
#[cfg(not(test))]
nsis_plugin::nsis_plugin!();

/* start-marker */
extern crate alloc;

use alloc::{borrow::ToOwned, vec, vec::Vec};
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
                RmEndSession, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
                RM_UNIQUE_PROCESS,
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

fn equal_name(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, TRUE)
                == CSTR_EQUAL
        }
}

fn visit_processes(name: &[u16], mut visit: impl FnMut(u32)) {
    unsafe {
        let snapshot = OwnedHandle::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
        if snapshot.is_invalid() {
            return;
        }
        let current_pid = GetCurrentProcessId();
        let mut entry = PROCESSENTRY32W {
            dwSize: mem::size_of::<PROCESSENTRY32W>() as u32,
            ..mem::zeroed()
        };
        let mut more = Process32FirstW(*snapshot, &mut entry);
        while more != FALSE {
            if entry.th32ProcessID != current_pid
                && entry
                    .szExeFile
                    .get(..name.len())
                    .is_some_and(|exe| equal_name(exe, name))
            {
                visit(entry.th32ProcessID);
            }
            more = Process32NextW(*snapshot, &mut entry);
        }
    }
}

fn get_processes(name: &str) -> Vec<u32> {
    let mut processes = Vec::new();
    visit_processes(&encode_utf16(name), |pid| processes.push(pid));
    processes
}

const MAX_PROCESS_PATH_LENGTH: usize = 32_768;

// Reference implementation: https://github.com/microsoft/inno-updater/blob/c2d70d5a6271ba0abda54bb8f759370d82c9a901/src/process.rs#L245
fn query_process_path(
    buffer: &mut Vec<u16>,
    mut query: impl FnMut(&mut [u16]) -> core::result::Result<usize, u32>,
) -> Option<&[u16]> {
    if buffer.is_empty() {
        buffer.resize(MAX_PATH as usize, 0);
    }
    loop {
        match query(buffer) {
            Ok(len) => return buffer.get(..len),
            Err(ERROR_INSUFFICIENT_BUFFER) if buffer.len() < MAX_PROCESS_PATH_LENGTH => {
                let size = (buffer.len() * 2).min(MAX_PROCESS_PATH_LENGTH);
                buffer.reserve_exact(size - buffer.len());
                buffer.resize(size, 0);
            }
            Err(_) => return None,
        }
    }
}

fn collect_instances(path: &str) -> core::result::Result<Vec<RM_UNIQUE_PROCESS>, u32> {
    let path: Vec<_> = encode_utf16(path);
    let name = path
        .rsplit(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .next()
        .unwrap_or_default();
    // encode_utf16 includes the trailing NUL even for an empty filename.
    if name == [0] {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let mut instances = Vec::new();
    let mut image = Vec::new();
    // A process may exit or deny access. Keep scanning for other instances.
    visit_processes(name, |pid| unsafe {
        let process = OwnedHandle::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid));
        if process.is_invalid() {
            return;
        }
        let Some(process_path) = query_process_path(&mut image, |buffer| {
            let mut len = buffer.len() as u32;
            if QueryFullProcessImageNameW(*process, 0, buffer.as_mut_ptr(), &mut len) == FALSE {
                Err(GetLastError())
            } else {
                Ok(len as usize)
            }
        }) else {
            return;
        };
        // QueryFullProcessImageNameW excludes the trailing NUL from its length.
        if equal_name(process_path, &path[..path.len() - 1]) {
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
                return;
            }
            instances.push(app);
        }
    });
    Ok(instances)
}

fn register_instances(path: &str) -> core::result::Result<Option<u32>, u32> {
    let instances = collect_instances(path)?;
    if instances.is_empty() {
        return Ok(None);
    }
    let mut session = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
            // Preserve the installer's fallback when Restart Manager is unavailable.
            return Ok(None);
        }
        let error = RmRegisterResources(
            session,
            0,
            ptr::null(),
            instances.len() as u32,
            instances.as_ptr(),
            0,
            ptr::null(),
        );
        if error != 0 {
            RmEndSession(session);
            return Err(error);
        }
    }
    Ok(Some(session))
}

nsis_fn! {
    /// Register all instances of an absolute executable path in one Restart Manager session.
    /// Pop the Win32 status first, then the session handle (empty if none).
    /// The caller must end any returned session with RmEndSession, including handle 0.
    fn RegisterAppInstances(nsis: &mut Nsis) -> Result<()> {
        let path = nsis.stack.pop()?;
        match register_instances(&path) {
            Ok(Some(session)) => {
                let result = nsis.stack.push_int(session as isize).and_then(|_| nsis.stack.push_int(0));
                if result.is_err() {
                    unsafe { RmEndSession(session); }
                }
                result
            }
            other => {
                nsis.stack.push("")?;
                nsis.stack.push_int(other.err().unwrap_or(0) as isize)
            }
        }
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
        let mut buffer = Vec::new();
        let initial = MAX_PATH as usize;
        let path = query_process_path(&mut buffer, |buf| {
            if buf.len() == initial {
                return Err(ERROR_INSUFFICIENT_BUFFER);
            }
            assert_eq!(buf.len(), initial * 2);
            Ok(initial + 1)
        })
        .unwrap();
        assert_eq!(path.len(), initial + 1);
        let short = query_process_path(&mut buffer, |buf| {
            assert_eq!(buf.len(), initial * 2);
            buf[0] = 42;
            Ok(1)
        });
        assert_eq!(short, Some([42].as_slice()));
    }

    #[test]
    fn process_path_skips_errors_and_limits_growth() {
        let mut buffer = Vec::new();
        assert!(query_process_path(&mut buffer, |_| Err(ERROR_ACCESS_DENIED)).is_none());
        assert_eq!(buffer.len(), MAX_PATH as usize);
        assert!(query_process_path(&mut buffer, |_| Err(ERROR_INSUFFICIENT_BUFFER)).is_none());
        assert_eq!(buffer.len(), MAX_PROCESS_PATH_LENGTH);
    }

    #[test]
    fn reject_empty_filename() {
        assert_eq!(collect_instances("").err(), Some(ERROR_INVALID_PARAMETER));
        assert_eq!(
            collect_instances(r"C:\").err(),
            Some(ERROR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn register_missing_app() {
        let mut installer = TestInstaller::stock();
        installer.push(r"C:\missing\nsis-process-test-missing.exe");
        installer.call(RegisterAppInstances);
        assert_eq!(installer.pop().as_deref(), Some("0"));
        assert_eq!(installer.pop().as_deref(), Some(""));
        assert!(!installer.error());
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
