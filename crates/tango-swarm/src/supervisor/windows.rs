//! Windows process supervision: children are started suspended, assigned to a
//! Job Object with `KILL_ON_JOB_CLOSE`, then resumed. Stopping terminates the
//! entire job.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use windows_sys::Win32::Foundation::{
    CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_APPEND_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};

use crate::supervisor::{log_paths, ExitInfo, ProcessSpec, SupervisorError};

struct OwnedHandle(HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub(crate) struct PlatformChild {
    process: OwnedHandle,
}

impl PlatformChild {
    pub(crate) fn wait(self) -> Result<ExitInfo, SupervisorError> {
        let wait = unsafe { WaitForSingleObject(self.process.raw(), u32::MAX) };
        if wait != WAIT_OBJECT_0 {
            return Err(SupervisorError::Io(format!(
                "WaitForSingleObject failed: {}",
                io::Error::last_os_error()
            )));
        }
        let mut code: u32 = 0;
        if unsafe { GetExitCodeProcess(self.process.raw(), &mut code) } == 0 {
            return Err(SupervisorError::Io(format!(
                "GetExitCodeProcess failed: {}",
                io::Error::last_os_error()
            )));
        }
        Ok(ExitInfo {
            code: Some(code as i32),
            signal: None,
            success: code == 0,
        })
    }
}

#[derive(Clone)]
pub(crate) struct TreeHandle {
    job: Arc<OwnedHandle>,
}

impl TreeHandle {
    pub(crate) fn terminate(&self, _force: bool) -> Result<(), SupervisorError> {
        if unsafe { TerminateJobObject(self.job.raw(), 1) } == 0 {
            let error = io::Error::last_os_error();
            // Terminating an already-empty/exited job may report access denied
            // or invalid state depending on Windows version; ignore those.
            if error.raw_os_error() != Some(5) {
                return Err(SupervisorError::Io(format!(
                    "TerminateJobObject failed: {error}"
                )));
            }
        }
        Ok(())
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c.is_whitespace() || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(backslashes * 2 + 1));
            out.push('"');
            backslashes = 0;
        } else {
            if backslashes > 0 {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
            }
            out.push(ch);
        }
    }
    if backslashes > 0 {
        out.push_str(&"\\".repeat(backslashes * 2));
    }
    out.push('"');
    out
}

fn build_command_line(spec: &ProcessSpec) -> Vec<u16> {
    let is_cmd = spec
        .program
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("cmd.exe") || name.eq_ignore_ascii_case("cmd"))
        .unwrap_or(false);
    let mut line = format!("\"{}\"", spec.program.to_string_lossy());
    if is_cmd && spec.args.len() >= 2 && spec.args[0].eq_ignore_ascii_case("/C") {
        // cmd.exe /S /C takes the remaining script verbatim; backslash-escaping its
        // internal quotes (the normal argv rule) corrupts the PowerShell command.
        line.push_str(" /S /C \"");
        line.push_str(&spec.args[1]);
        line.push('"');
        return line.encode_utf16().chain(std::iter::once(0)).collect();
    }
    for arg in &spec.args {
        line.push(' ');
        line.push_str(&quote_arg(arg));
    }
    line.encode_utf16().chain(std::iter::once(0)).collect()
}

/// System variables a Windows child needs to start ordinary programs when the
/// caller supplies a minimal explicit environment (mirrors the Unix `PATH`
/// fallback). Only these fixed names are inherited; host secrets stay out.
fn effective_env(env: &[(String, String)]) -> Vec<(String, String)> {
    let mut entries = env.to_vec();
    for key in [
        "SystemRoot",
        "windir",
        "ComSpec",
        "PATH",
        "PATHEXT",
        "TEMP",
        "TMP",
    ] {
        if entries
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(key))
        {
            continue;
        }
        if let Some(value) = std::env::var_os(key) {
            entries.push((key.to_string(), value.to_string_lossy().into_owned()));
        }
    }
    entries
}

fn build_env_block(env: &[(String, String)]) -> Vec<u16> {
    let mut entries: Vec<(String, String)> = env.to_vec();
    // On Windows the environment block must be sorted case-insensitively.
    entries.sort_by(|a, b| a.0.to_uppercase().cmp(&b.0.to_uppercase()));
    let mut block: Vec<u16> = Vec::new();
    for (key, value) in entries {
        if key.contains('\0') || value.contains('\0') || key.is_empty() {
            continue;
        }
        let entry = format!("{key}={value}");
        block.extend(entry.encode_utf16());
        block.push(0);
    }
    if block.is_empty() || *block.last().unwrap_or(&1) != 0 {
        block.push(0);
    }
    block.push(0);
    block
}

fn open_log(path: &Path) -> Result<OwnedHandle, SupervisorError> {
    let wide_path = wide(path.as_os_str());
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_APPEND_DATA,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_ALWAYS,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(SupervisorError::Io(format!(
            "open log {}: {}",
            path.display(),
            io::Error::last_os_error()
        )));
    }
    let owned = OwnedHandle(handle);
    if unsafe { SetHandleInformation(owned.raw(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(SupervisorError::Io(format!(
            "SetHandleInformation failed: {}",
            io::Error::last_os_error()
        )));
    }
    let _ = crate::paths::restrict_file_permissions(path, 0o600);
    Ok(owned)
}

pub(crate) fn spawn(
    spec: &ProcessSpec,
    id: &str,
) -> Result<(PlatformChild, TreeHandle, u32, Option<String>), SupervisorError> {
    std::fs::create_dir_all(&spec.log_dir)?;
    let _ = crate::paths::restrict_root_permissions(&spec.log_dir);
    let (stdout_path, stderr_path) = log_paths(&spec.log_dir, id);
    let stdout = open_log(&stdout_path)?;
    let stderr = open_log(&stderr_path)?;

    let job_handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job_handle.is_null() {
        return Err(SupervisorError::Io(format!(
            "CreateJobObjectW failed: {}",
            io::Error::last_os_error()
        )));
    }
    let job = OwnedHandle(job_handle);
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(SupervisorError::Io(format!(
            "SetInformationJobObject failed: {}",
            io::Error::last_os_error()
        )));
    }

    // Build a handle list containing exactly the two log handles.
    let mut handles: [HANDLE; 2] = [stdout.raw(), stderr.raw()];
    let mut attr_size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
    }
    let mut attr_storage = vec![0u8; attr_size.max(1)];
    let attr_list = attr_storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
        return Err(SupervisorError::Io(format!(
            "InitializeProcThreadAttributeList failed: {}",
            io::Error::last_os_error()
        )));
    }
    struct AttrGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _attr_guard = AttrGuard(attr_list);
    if unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_mut_ptr() as *const core::ffi::c_void,
            std::mem::size_of::<[HANDLE; 2]>(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(SupervisorError::Io(format!(
            "UpdateProcThreadAttribute failed: {}",
            io::Error::last_os_error()
        )));
    }

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = std::ptr::null_mut();
    startup.StartupInfo.hStdOutput = stdout.raw();
    startup.StartupInfo.hStdError = stderr.raw();
    startup.lpAttributeList = attr_list;

    let mut command_line = build_command_line(spec);
    let cwd = wide(spec.cwd.as_os_str());
    let env_block = build_env_block(&effective_env(&spec.env));
    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let created = unsafe {
        CreateProcessW(
            std::ptr::null(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            env_block.as_ptr() as *const core::ffi::c_void,
            cwd.as_ptr(),
            &startup as *const _ as *const STARTUPINFOW,
            &mut process_info,
        )
    };
    if created == 0 {
        return Err(SupervisorError::Spawn(format!(
            "CreateProcessW failed: {}",
            io::Error::last_os_error()
        )));
    }
    let process = OwnedHandle(process_info.hProcess);
    let thread = OwnedHandle(process_info.hThread);
    if unsafe { AssignProcessToJobObject(job.raw(), process.raw()) } == 0 {
        let error = io::Error::last_os_error();
        unsafe {
            TerminateJobObject(job.raw(), 1);
        }
        return Err(SupervisorError::Spawn(format!(
            "AssignProcessToJobObject failed: {error}"
        )));
    }
    if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
        let error = io::Error::last_os_error();
        unsafe {
            TerminateJobObject(job.raw(), 1);
        }
        return Err(SupervisorError::Spawn(format!(
            "ResumeThread failed: {error}"
        )));
    }
    let pid = process_info.dwProcessId;
    let _ = spec;
    Ok((
        PlatformChild { process },
        TreeHandle { job: Arc::new(job) },
        pid,
        None,
    ))
}
