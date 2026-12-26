//! Windows AppContainer sandbox launcher.
//!
//! Worker commands are wrapped in an AppContainer with no network capabilities. The Runtime's
//! helper entry point (`__sandbox_exec`) grants the AppContainer SID access only to the task
//! worktree, the repository's Git common directory, a per-sandbox temp scratch directory, and
//! (for native agent workers) an isolated temp TANGO_HOME. Everything else in the user profile
//! is unreadable/unwritable to the container and network access is denied by the AppContainer
//! token itself.

#![cfg(windows)]

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    BuildTrusteeWithSidW, ConvertSidToStringSidW, ConvertStringSidToSidW, GetNamedSecurityInfoW,
    SetEntriesInAclW, SetNamedSecurityInfoW, ACCESS_MODE, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    REVOKE_ACCESS, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    FreeSid, ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    STARTUPINFOW,
};

const HRESULT_ALREADY_EXISTS: i32 = 0x8007_00B7u32 as i32;
const WAIT_OBJECT_0: u32 = 0;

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

fn build_command_line(program: &Path, args: &[String]) -> Vec<u16> {
    let is_cmd = program
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("cmd.exe") || name.eq_ignore_ascii_case("cmd"))
        .unwrap_or(false);
    let mut line = format!("\"{}\"", program.to_string_lossy());
    if is_cmd && args.len() >= 2 && args[0].eq_ignore_ascii_case("/C") {
        // cmd.exe has its own quote rules (backslash is not an escape): wrap the whole
        // command once and let /S strip only the outer pair, preserving inner quotes.
        line.push_str(" /S /C \"");
        line.push_str(&args[1]);
        line.push('"');
        return line.encode_utf16().chain(std::iter::once(0)).collect();
    }
    for arg in args {
        line.push(' ');
        line.push_str(&quote_arg(arg));
    }
    line.encode_utf16().chain(std::iter::once(0)).collect()
}

struct OwnedSid(PSID);
impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                FreeSid(self.0);
            }
        }
    }
}

fn ensure_profile(name: &str) -> Result<OwnedSid, String> {
    let name_w = wide(OsStr::new(name));
    let display_w = wide(OsStr::new("Tango Swarm Worker"));
    let desc_w = wide(OsStr::new("Isolated Tango Swarm worker sandbox"));
    let mut sid: PSID = std::ptr::null_mut();
    let hr = unsafe {
        CreateAppContainerProfile(
            name_w.as_ptr(),
            display_w.as_ptr(),
            desc_w.as_ptr(),
            std::ptr::null(),
            0,
            &mut sid,
        )
    };
    if hr == HRESULT_ALREADY_EXISTS {
        let hr = unsafe { DeriveAppContainerSidFromAppContainerName(name_w.as_ptr(), &mut sid) };
        if hr < 0 || sid.is_null() {
            return Err(format!("DeriveAppContainerSidFromAppContainerName failed: 0x{hr:08x}"));
        }
    } else if hr < 0 || sid.is_null() {
        return Err(format!("CreateAppContainerProfile failed: 0x{hr:08x}"));
    }
    Ok(OwnedSid(sid))
}

fn sid_to_string(sid: PSID) -> Result<String, String> {
    let mut raw: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut raw) } == 0 || raw.is_null() {
        return Err(format!(
            "ConvertSidToStringSidW failed: {}",
            io::Error::last_os_error()
        ));
    }
    let mut len = 0usize;
    unsafe {
        while *raw.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(raw as *const u16, len));
        let _ = LocalFree(raw as HLOCAL);
        Ok(text)
    }
}

pub(crate) fn probe() -> bool {
    let suffix = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let name = format!("tango.swarm.probe.{suffix}");
    let root = std::env::temp_dir().join(format!("tango-swarm-probe-{suffix}"));
    let cwd = root.join("cwd");
    let scratch = root.join("scratch");
    let outside = root.join("outside.txt");
    let cleanup = |sid_text: Option<&str>, name_w: &[u16]| {
        if let Some(sid_text) = sid_text {
            revoke_modify(&cwd, sid_text);
            revoke_modify(&scratch, sid_text);
        }
        unsafe {
            let _ = DeleteAppContainerProfile(name_w.as_ptr());
        }
        let _ = std::fs::remove_dir_all(&root);
    };
    let name_w = wide(OsStr::new(&name));
    let result = (|| -> Result<bool, String> {
        std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
        let sid = ensure_profile(&name)?;
        let sid_text = sid_to_string(sid.0)?;
        let comspec = env_any(&["ComSpec", "COMSPEC"])
            .unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
        let program = resolve_program(&comspec);
        let args = vec![
            "/C".to_string(),
            format!(
                "(echo ok> inside.txt) & (echo bad> \"{}\" 2>nul)",
                outside.display()
            ),
        ];
        let outcome = launch_in_container(
            &program,
            &args,
            &cwd,
            &[cwd.clone(), scratch.clone()],
            &sid,
            &sid_text,
        );
        let passed = outcome.is_ok() && cwd.join("inside.txt").is_file() && !outside.exists();
        cleanup(Some(&sid_text), &name_w);
        Ok(passed)
    })();
    match result {
        Ok(ok) => ok,
        Err(_) => {
            cleanup(None, &name_w);
            false
        }
    }
}

const MODIFY_MASK: u32 =
    FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;
const READ_EXECUTE_MASK: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;

fn modify_path_acl(
    path: &Path,
    sid_text: &str,
    access_mode: ACCESS_MODE,
    mask: u32,
    inheritance: u32,
) -> Result<(), String> {
    let sid_w = wide(OsStr::new(sid_text));
    let mut sid: PSID = std::ptr::null_mut();
    if unsafe { ConvertStringSidToSidW(sid_w.as_ptr(), &mut sid) } == 0 || sid.is_null() {
        return Err(format!(
            "ConvertStringSidToSidW failed: {}",
            io::Error::last_os_error()
        ));
    }
    let path_w = wide(path.as_os_str());
    let mut old_dacl: *mut ACL = std::ptr::null_mut();
    let mut security_descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let opened = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut old_dacl,
            std::ptr::null_mut(),
            &mut security_descriptor,
        )
    };
    let outcome = if opened != 0 {
        Err(format!(
            "GetNamedSecurityInfoW {}: code {opened}",
            path.display()
        ))
    } else {
        let mut entry: EXPLICIT_ACCESS_W = unsafe { std::mem::zeroed() };
        entry.grfAccessPermissions = mask;
        entry.grfAccessMode = access_mode;
        entry.grfInheritance = inheritance;
        unsafe {
            BuildTrusteeWithSidW(&mut entry.Trustee, sid);
        }
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        let merged = unsafe { SetEntriesInAclW(1, &entry, old_dacl, &mut new_dacl) };
        if merged != 0 {
            Err(format!(
                "SetEntriesInAclW {}: code {merged}",
                path.display()
            ))
        } else {
            let applied = unsafe {
                SetNamedSecurityInfoW(
                    path_w.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    new_dacl,
                    std::ptr::null_mut(),
                )
            };
            if !new_dacl.is_null() {
                unsafe {
                    LocalFree(new_dacl as HLOCAL);
                }
            }
            if applied != 0 {
                Err(format!(
                    "SetNamedSecurityInfoW {}: code {applied}",
                    path.display()
                ))
            } else {
                Ok(())
            }
        }
    };
    unsafe {
        if !security_descriptor.is_null() {
            LocalFree(security_descriptor as HLOCAL);
        }
        if !sid.is_null() {
            LocalFree(sid as HLOCAL);
        }
    }
    outcome
}

fn apply_tree(
    path: &Path,
    sid_text: &str,
    access_mode: ACCESS_MODE,
    mask: u32,
    inheritance: u32,
    require_all: bool,
) -> Result<(), String> {
    let mut stack = vec![path.to_path_buf()];
    let mut first_error: Option<String> = None;
    while let Some(current) = stack.pop() {
        let metadata = std::fs::symlink_metadata(&current);
        let is_dir = metadata
            .as_ref()
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false);
        let is_symlink = metadata
            .as_ref()
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        if is_symlink {
            continue;
        }
        if is_dir {
            if let Ok(entries) = std::fs::read_dir(&current) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
        let result = modify_path_acl(
            &current,
            sid_text,
            access_mode,
            mask,
            if is_dir { inheritance } else { 0 },
        );
        if let Err(error) = result {
            if require_all {
                return Err(error);
            }
            first_error.get_or_insert(error);
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn grant_modify(path: &Path, sid_text: &str) -> Result<(), String> {
    apply_tree(
        path,
        sid_text,
        GRANT_ACCESS,
        MODIFY_MASK,
        SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        true,
    )
}

fn revoke_modify(path: &Path, sid_text: &str) {
    let _ = apply_tree(path, sid_text, REVOKE_ACCESS, 0, 0, false);
}

fn env_any(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// Builds an explicit UTF-16 environment block for the AppContainer child.
///
/// Profile-backed tools (PowerShell CLR, Git for Windows/MSYS, cmd autostart)
/// fail with `STATUS_DLL_INIT_FAILED` when their profile paths point into a
/// deleted sandbox directory or a profile the container cannot read. Point
/// those variables at the private scratch directory for the child only; never
/// mutate the supervisor process environment (`probe()` runs in worker
/// processes too, and deleting its scratch would poison later commands).
fn container_environment(appdata: Option<&Path>) -> Vec<u16> {
    let mut entries: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(key, value)| {
            let key = key.into_string().ok()?;
            let value = value.to_string_lossy().into_owned();
            if key.contains('\0') || value.contains('\0') {
                return None;
            }
            Some((key, value))
        })
        .collect();
    let set = |entries: &mut Vec<(String, String)>, key: &str, value: String| {
        if let Some((_, existing)) = entries
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
        {
            *existing = value;
        } else {
            entries.push((key.to_string(), value));
        }
    };
    if let Some(appdata) = appdata {
        let dir = appdata.to_string_lossy().into_owned();
        for key in [
            "LOCALAPPDATA",
            "APPDATA",
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
        ] {
            set(&mut entries, key, dir.clone());
        }
    } else {
        // Synthesize the standard profile locations when a caller supplied a
        // minimal environment block.
        let has = |entries: &[(String, String)], key: &str| {
            entries
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case(key) && !value.is_empty())
        };
        if let Some(user) = entries
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("USERPROFILE"))
            .map(|(_, value)| PathBuf::from(value))
        {
            let local = user.join("AppData").join("Local");
            let roaming = user.join("AppData").join("Roaming");
            if !has(&entries, "LOCALAPPDATA") {
                set(&mut entries, "LOCALAPPDATA", local.display().to_string());
            }
            if !has(&entries, "APPDATA") {
                set(&mut entries, "APPDATA", roaming.display().to_string());
            }
            if !has(&entries, "TEMP") || !has(&entries, "TMP") {
                let temp = local.join("Temp").display().to_string();
                if !has(&entries, "TEMP") {
                    set(&mut entries, "TEMP", temp.clone());
                }
                if !has(&entries, "TMP") {
                    set(&mut entries, "TMP", temp);
                }
            }
        }
    }
    entries.sort_by(|a, b| a.0.to_uppercase().cmp(&b.0.to_uppercase()));
    let mut block = Vec::new();
    for (key, value) in entries {
        block.extend(format!("{key}={value}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

fn system_root() -> Option<PathBuf> {
    env_any(&["SystemRoot", "SYSTEMROOT", "windir", "WINDIR"]).map(PathBuf::from)
}

fn under_system(path: &Path) -> bool {
    system_root()
        .map(|root| path.starts_with(root))
        .unwrap_or(false)
}

fn resolve_program(program: &str) -> PathBuf {
    let candidate = PathBuf::from(program);
    if candidate.components().count() > 1 || candidate.is_absolute() || candidate.exists() {
        if candidate.is_absolute() || candidate.exists() {
            return candidate;
        }
    }
    let extensions = env_any(&["PATHEXT", "PathExt"])
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let path_var = env_any(&["PATH", "Path"]).unwrap_or_default();
    for dir in std::env::split_paths(OsStr::new(&path_var)) {
        let direct = dir.join(program);
        if direct.is_file() {
            return direct;
        }
        for ext in extensions.split(';').filter(|e| !e.is_empty()) {
            let mut name = program.to_string();
            if !name.to_ascii_lowercase().ends_with(&ext.to_ascii_lowercase()) {
                name.push_str(ext);
            }
            let candidate = dir.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    candidate
}

fn grant_program_access(program: &Path, sid_text: &str) {
    if under_system(program) {
        return;
    }
    let _ = modify_path_acl(program, sid_text, GRANT_ACCESS, READ_EXECUTE_MASK, 0);
    if let Some(parent) = program.parent() {
        // DLLs/scripts living beside the executable (e.g. a Tango install directory).
        let _ = apply_tree(
            parent,
            sid_text,
            GRANT_ACCESS,
            READ_EXECUTE_MASK,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            false,
        );
    }
}

struct ExecutionResult {
    code: i32,
}

fn launch_in_container(
    program: &Path,
    args: &[String],
    cwd: &Path,
    writable: &[PathBuf],
    sid: &OwnedSid,
    sid_text: &str,
) -> Result<ExecutionResult, String> {
    for path in writable {
        if path.exists() {
            grant_modify(path, sid_text)?;
        }
    }
    // The AppContainer token cannot read the parent profile. Give the child an
    // explicit environment whose profile paths point at the private writable
    // scratch directory, without mutating this supervisor process's own vars.
    let appdata = writable
        .iter()
        .find(|path| path.as_path() != cwd && path.exists());
    let env_block = container_environment(appdata.map(|path| path.as_path()));
    grant_program_access(program, sid_text);

    let mut capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: sid.0,
        Capabilities: std::ptr::null_mut::<SID_AND_ATTRIBUTES>(),
        CapabilityCount: 0,
        Reserved: 0,
    };

    let mut attr_size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
    }
    let mut attr_storage = vec![0u8; attr_size.max(1)];
    let attr_list = attr_storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
        return Err(format!(
            "InitializeProcThreadAttributeList failed: {}",
            io::Error::last_os_error()
        ));
    }
    struct AttrGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _guard = AttrGuard(attr_list);
    if unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            &mut capabilities as *mut SECURITY_CAPABILITIES as *const core::ffi::c_void,
            std::mem::size_of::<SECURITY_CAPABILITIES>(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(format!(
            "UpdateProcThreadAttribute failed: {}",
            io::Error::last_os_error()
        ));
    }

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    startup.StartupInfo.hStdOutput = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    startup.StartupInfo.hStdError = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    startup.lpAttributeList = attr_list;

    // A Windows sandbox helper is spawned by `sandbox::shell_command` / `program_command`.
    let command_line = build_command_line(program, args);
    let cwd_w = wide(cwd.as_os_str());
    let app_w = wide(program.as_os_str());
    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let created = unsafe {
        CreateProcessW(
            app_w.as_ptr(),
            command_line.as_ptr() as *mut u16,
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env_block.as_ptr() as *const core::ffi::c_void,
            cwd_w.as_ptr(),
            &startup.StartupInfo as *const STARTUPINFOW,
            &mut process_info,
        )
    };
    if created == 0 {
        return Err(format!(
            "CreateProcessW in AppContainer failed: {}",
            io::Error::last_os_error()
        ));
    }
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
    let process = HandleGuard(process_info.hProcess);
    let _thread = HandleGuard(process_info.hThread);
    let wait = unsafe { WaitForSingleObject(process.0, u32::MAX) };
    if wait != WAIT_OBJECT_0 {
        return Err(format!(
            "WaitForSingleObject failed: {}",
            io::Error::last_os_error()
        ));
    }
    let mut code: u32 = 1;
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Err(format!(
            "GetExitCodeProcess failed: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(ExecutionResult { code: code as i32 })
}

fn parse_args(args: &[String]) -> Result<(String, PathBuf, Vec<PathBuf>, PathBuf, Vec<String>), String> {
    let mut profile: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut writable = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            index += 1;
            break;
        }
        let next = |index: &mut usize, name: &str| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match arg {
            "--profile" => profile = Some(next(&mut index, "--profile")?),
            "--cwd" => cwd = Some(PathBuf::from(next(&mut index, "--cwd")?)),
            "--writable" => writable.push(PathBuf::from(next(&mut index, "--writable")?)),
            other => return Err(format!("unknown sandbox option {other:?}")),
        }
        index += 1;
    }
    let profile = profile.ok_or_else(|| "missing --profile".to_string())?;
    let cwd = cwd.ok_or_else(|| "missing --cwd".to_string())?;
    let Some(program) = args.get(index).cloned() else {
        return Err("missing program after --".into());
    };
    let program_args = args[index + 1..].to_vec();
    Ok((profile, cwd, writable, PathBuf::from(program), program_args))
}

/// Internal entry point invoked by `tango-swarm-runtime __sandbox_exec`.
pub fn run(args: &[String]) -> i32 {
    let parsed = match parse_args(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("tango-swarm-runtime: sandbox-exec: {error}");
            return 125;
        }
    };
    let (profile, cwd, mut writable, program, program_args) = parsed;
    if let Ok(agent_home) = std::env::var("TANGO_HOME") {
        let home = PathBuf::from(agent_home);
        if home.starts_with(std::env::temp_dir()) && home.exists() && !writable.contains(&home) {
            writable.push(home);
        }
    }
    let sid = match ensure_profile(&profile) {
        Ok(sid) => sid,
        Err(error) => {
            eprintln!("tango-swarm-runtime: sandbox-exec: {error}");
            return 125;
        }
    };
    let sid_text = match sid_to_string(sid.0) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("tango-swarm-runtime: sandbox-exec: {error}");
            return 125;
        }
    };
    let resolved = resolve_program(&program.to_string_lossy());
    let mut program = resolved;
    let mut args = program_args;
    let ext = program
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "bat" || ext == "cmd" {
        let comspec = env_any(&["ComSpec", "COMSPEC"])
            .unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
        let mut raw = quote_arg(&program.to_string_lossy());
        for arg in &args {
            raw.push(' ');
            raw.push_str(&quote_arg(arg));
        }
        program = PathBuf::from(comspec);
        args = vec!["/C".to_string(), raw];
    }
    let result = launch_in_container(&program, &args, &cwd, &writable, &sid, &sid_text);
    for path in &writable {
        revoke_modify(path, &sid_text);
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with("tango-swarm-tmp-") {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }
    let name_w = wide(OsStr::new(&profile));
    let _ = unsafe { DeleteAppContainerProfile(name_w.as_ptr()) };
    match result {
        Ok(result) => result.code,
        Err(error) => {
            eprintln!("tango-swarm-runtime: sandbox-exec: {error}");
            125
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16_text(line: &[u16]) -> String {
        String::from_utf16_lossy(&line[..line.len().saturating_sub(1)])
    }

    #[test]
    fn cmd_shell_commands_use_raw_slash_c_quoting() {
        let program = Path::new(r"C:\Windows\System32\cmd.exe");
        let line = build_command_line(
            program,
            &[
                "/C".to_string(),
                r#"powershell -NoProfile -Command "$a = 'x'" & echo done"#.to_string(),
            ],
        );
        assert_eq!(
            utf16_text(&line),
            r#""C:\Windows\System32\cmd.exe" /S /C "powershell -NoProfile -Command "$a = 'x'" & echo done""#
        );
    }

    #[test]
    fn direct_program_arguments_preserve_newlines_in_quotes() {
        let program = Path::new(r"C:\tools\tango.exe");
        let line = build_command_line(
            program,
            &[
                "--format".to_string(),
                "json".to_string(),
                "Implement:\nline two".to_string(),
            ],
        );
        let text = utf16_text(&line);
        assert!(text.contains("\"C:\\tools\\tango.exe\" --format json \"Implement:\nline two\""));
    }

    #[test]
    fn container_environment_redirects_profile_paths_without_mutating_parent() {
        use std::sync::Mutex;
        static ENV: Mutex<()> = Mutex::new(());
        let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let before_profile = std::env::var_os("USERPROFILE");
        let before_temp = std::env::var_os("TEMP");
        let scratch = std::env::temp_dir().join("tango-swarm-container-env-test");
        let block = container_environment(Some(&scratch));
        assert_eq!(std::env::var_os("USERPROFILE"), before_profile);
        assert_eq!(std::env::var_os("TEMP"), before_temp);
        let decoded = String::from_utf16_lossy(&block);
        for key in [
            "LOCALAPPDATA",
            "APPDATA",
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
        ] {
            let expected = format!("{key}={}", scratch.display());
            assert!(decoded.contains(&expected), "missing {expected}: {decoded}");
        }
        assert!(block.ends_with(&[0, 0]), "environment block needs double NUL");
    }

    #[test]
    fn helper_parser_requires_profile_cwd_and_program() {
        assert!(parse_args(&["--profile".into()]).is_err());
        let parsed = parse_args(&[
            "--profile".into(),
            "p".into(),
            "--cwd".into(),
            r"C:\work".into(),
            "--writable".into(),
            r"C:\work".into(),
            "--".into(),
            "cmd".into(),
            "/C".into(),
            "echo hi".into(),
        ])
        .unwrap();
        assert_eq!(parsed.0, "p");
        assert_eq!(parsed.1, PathBuf::from(r"C:\work"));
        assert_eq!(parsed.2, vec![PathBuf::from(r"C:\work")]);
        assert_eq!(parsed.3, PathBuf::from("cmd"));
        assert_eq!(parsed.4, vec!["/C".to_string(), "echo hi".to_string()]);
    }
}
