//! The Windows Service Control Manager starts two services. The network
//! worker runs as LocalService. A local-only broker owns the console helper.

use crate::{
    Host, HostConfig,
    access::replace,
    input::{HeldInput, Input, InputResult},
    screen::{CursorShape, Display, Frame, Geometry, Screen},
};
use anyhow::{Context, Result, ensure};
use rill_protocol::Role;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc as async_mpsc, oneshot, watch};
use windows_service::{
    define_windows_service,
    service::{
        Service, ServiceAccess, ServiceControl, ServiceControlAccept, ServiceDependency,
        ServiceErrorControl, ServiceExitCode, ServiceInfo, ServiceSidType, ServiceStartType,
        ServiceState, ServiceStatus, ServiceType, UserEventCode,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_NOT_ALL_ASSIGNED, ERROR_PIPE_CONNECTED, ERROR_SERVICE_NOT_ACTIVE,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
    },
    Security::{
        AdjustTokenPrivileges,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetNamedSecurityInfoW, GetSecurityInfo, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
        },
        DuplicateTokenEx, GetTokenInformation, IsWellKnownSid, LookupPrivilegeValueW,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_PRIVILEGE_ENABLED,
        SECURITY_ATTRIBUTES, SecurityImpersonation, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER, TokenPrimary, TokenSessionId, TokenUser,
        WELL_KNOWN_SID_TYPE,
        WinBuiltinAdministratorsSid, WinLocalServiceSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_FIRST_PIPE_INSTANCE,
        PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
    },
    System::{
        EventLog::{
            DeregisterEventSource, EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE,
            RegisterEventSourceW, ReportEventW,
        },
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
        },
        RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId},
        StationsAndDesktops::{
            CloseDesktop, DESKTOP_JOURNALPLAYBACK, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS,
            GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop,
            UOI_IO, UOI_NAME,
        },
        Threading::{
            CREATE_NO_WINDOW, CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId,
            GetCurrentThreadId, GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION,
            STARTUPINFOW, TerminateProcess, WaitForSingleObject,
        },
    },
};

const BROKER: &str = "RillConsole";
const TRANSPORT: &str = "RillTransport";
const UPDATE_CONTROL: u32 = 128;
const ADMIN: &str = r"\\.\pipe\Rill.Management.1";
const FRAMES: &str = r"\\.\pipe\Rill.Display.1";
const INPUT: &str = r"\\.\pipe\Rill.Input.2";
// The deterministic service SID for the SCM name RillTransport.
const TRANSPORT_SID: &str = "S-1-5-80-3601825723-897998506-2004219396-3335432892-1408147520";

fn service_acl() -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;{TRANSPORT_SID})")
}

fn helper_pipe_acl() -> String {
    // The transport verifies the owner as well as relying on the service ACL.
    format!("O:SY{}", service_acl())
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}

fn system_data() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("ProgramData").context("ProgramData is unavailable")?)
            .join("Rill"),
    )
}

fn read_message<T: DeserializeOwned>(pipe: &mut File) -> Result<T> {
    let mut length = [0; 4];
    pipe.read_exact(&mut length)?;
    let size = u32::from_le_bytes(length) as usize;
    ensure!(size <= 64 * 1024, "local message too large");
    let mut data = vec![0; size];
    pipe.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}

fn write_message<T: Serialize>(pipe: &mut File, value: &T) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= 64 * 1024, "local message too large");
    pipe.write_all(&(data.len() as u32).to_le_bytes())?;
    pipe.write_all(&data)?;
    Ok(())
}

fn server(name: &str, descriptor: &str) -> Result<File> {
    unsafe {
        let mut acl: PSECURITY_DESCRIPTOR = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(descriptor).as_ptr(),
            1,
            &mut acl,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: acl,
            bInheritHandle: 0,
        };
        let pipe = CreateNamedPipeW(
            wide(name).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            1000,
            &attributes,
        );
        LocalFree(acl);
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let file = File::from_raw_handle(pipe);
        if ConnectNamedPipe(pipe, null_mut()) == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
            return Err(io::Error::last_os_error().into());
        }
        Ok(file)
    }
}

fn client(name: &str, owner: WELL_KNOWN_SID_TYPE) -> Result<File> {
    unsafe {
        WaitNamedPipeW(wide(name).as_ptr(), 400);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS)
        .open(name)
        .with_context(|| format!("open local pipe {name}"))?;
    unsafe {
        let mut sid: PSID = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let result = GetSecurityInfo(
            file.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut sid,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        let authorized = result == 0 && !sid.is_null() && IsWellKnownSid(sid, owner) != 0;
        if !descriptor.is_null() {
            LocalFree(descriptor);
        }
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32))
                .context("read local pipe owner");
        }
        ensure!(authorized, "local pipe owner did not match the expected service identity");
    }
    Ok(file)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Management {
    Status,
    Configure { config: HostConfig },
    Stop,
    Invite { role: Role },
    Select { id: String },
    Revoke { id: String },
}

#[derive(Serialize, Deserialize)]
struct ManagementReply {
    value: Value,
    error: Option<String>,
}

pub async fn manage(command: Management) -> Result<Option<Value>> {
    let job = tokio::task::spawn_blocking(move || -> Result<Option<Value>> {
        let mut connection = match client(ADMIN, WinLocalServiceSid) {
            Ok(pipe) => pipe,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.context("could not contact the boot service")),
        };
        write_message(&mut connection, &command)?;
        let reply: ManagementReply = read_message(&mut connection)?;
        if let Some(error) = reply.error {
            anyhow::bail!("{error}");
        }
        Ok(Some(reply.value))
    });
    tokio::time::timeout(Duration::from_secs(6), job).await??
}

define_windows_service!(broker_main, broker_dispatch);
define_windows_service!(transport_main, transport_dispatch);

pub fn run_broker() -> Result<()> {
    service_dispatcher::start(BROKER, broker_main)?;
    Ok(())
}

pub fn run_transport() -> Result<()> {
    service_dispatcher::start(TRANSPORT, transport_main)?;
    Ok(())
}

pub fn request_update() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager
        .open_service(BROKER, ServiceAccess::USER_DEFINED_CONTROL)
        .context("open the installed Rill Console service")?;
    let code = UserEventCode::from_raw(UPDATE_CONTROL).expect("valid service control code");
    service.notify(code).context("request a Rill update check")?;
    Ok(())
}

pub fn install() -> Result<()> {
    let binary = std::env::current_exe()?.canonicalize()?;
    let root =
        PathBuf::from(std::env::var_os("ProgramFiles").context("Program Files is unavailable")?)
            .canonicalize()?;
    ensure!(
        binary.starts_with(root),
        "install Rill in Program Files to enable the Windows services"
    );
    let owner = current_user()?;
    let folder = system_data()?;
    create_service_folder(&folder)?;
    let owner_file = folder.join("owner.sid");
    // Automatic installers run as LocalSystem. Keep the existing desktop operator.
    if owner != "S-1-5-18" || !owner_file.try_exists()? {
        replace(&owner_file, owner.as_bytes())?;
    }
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )?;
    let sync = ServiceAccess::QUERY_STATUS
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START
        | ServiceAccess::STOP;
    let register = |name: &str, label: &str, argument: &str, network: bool| -> Result<Service> {
        let info = ServiceInfo {
            name: name.into(),
            display_name: label.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: binary.clone(),
            launch_arguments: vec![argument.into()],
            dependencies: if network {
                vec![ServiceDependency::Service(BROKER.into())]
            } else {
                vec![]
            },
            account_name: network.then(|| "NT AUTHORITY\\LocalService".into()),
            account_password: None,
        };
        if let Some(existing) = open_service(&manager, name, sync)? {
            stop_service(&existing)?;
            existing.change_config(&info)?;
            Ok(existing)
        } else {
            Ok(manager.create_service(&info, sync)?)
        }
    };
    let broker = register(BROKER, "Rill Console", "--broker-service", false)?;
    let transport = register(TRANSPORT, "Rill Transport", "--transport-service", true)?;
    transport.set_config_service_sid_info(ServiceSidType::Unrestricted)?;
    if broker.query_status()?.current_state == ServiceState::Stopped {
        broker.start::<OsString>(&[])?;
    }
    transport.start::<OsString>(&[])?;
    Ok(())
}

pub fn stop_installed(remove: bool) -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::STOP
        | if remove {
            ServiceAccess::DELETE
        } else {
            ServiceAccess::empty()
        };
    for name in [TRANSPORT, BROKER] {
        if let Some(service) = open_service(&manager, name, access)? {
            stop_service(&service)?;
            if remove {
                service.delete()?;
            }
        }
    }
    Ok(())
}

fn open_service(
    manager: &ServiceManager,
    name: &str,
    access: ServiceAccess,
) -> Result<Option<Service>> {
    match manager.open_service(name, access) {
        Ok(service) => Ok(Some(service)),
        Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1060) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn stop_service(service: &Service) -> Result<()> {
    match service.query_status()?.current_state {
        ServiceState::Stopped => return Ok(()),
        ServiceState::StopPending => {}
        _ => {
            service.stop()?;
        }
    }
    for _ in 0..60 {
        if service.query_status()?.current_state == ServiceState::Stopped {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("the Windows service did not stop")
}

fn create_service_folder(folder: &std::path::Path) -> Result<()> {
    unsafe {
        let mut acl: PSECURITY_DESCRIPTOR = null_mut();
        let sddl =
            format!("O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{TRANSPORT_SID})");
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            1,
            &mut acl,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: acl,
            bInheritHandle: 0,
        };
        let path = wide(folder.as_os_str());
        let result = CreateDirectoryW(path.as_ptr(), &attributes);
        let error = GetLastError();
        LocalFree(acl);
        ensure!(
            result != 0 || error == 183,
            "cannot prepare the service data directory"
        );
        let metadata = fs::symlink_metadata(folder)?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "invalid service data directory"
        );
        let mut owner = null_mut();
        let mut descriptor = null_mut();
        let security = GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        let trusted = security == 0
            && !owner.is_null()
            && (IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
                || IsWellKnownSid(owner, WinLocalSystemSid) != 0);
        if !descriptor.is_null() {
            LocalFree(descriptor);
        }
        ensure!(
            trusted,
            "service data directory must be owned by Windows administrators"
        );
    }
    Ok(())
}

fn current_user() -> Result<String> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let token = OwnedHandle(token);
        let owner = token_user(token.0)?;
        let sid = (*(owner.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let mut value = null_mut();
        if ConvertSidToStringSidW(sid, &mut value) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let mut length = 0;
        while *value.add(length) != 0 {
            length += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(value, length));
        LocalFree(value.cast());
        Ok(result)
    }
}

fn broker_dispatch(_: Vec<OsString>) {
    let (request, requests) = async_mpsc::channel(1);
    let _ = dispatch(BROKER, Some(request), |stop| broker(stop, requests));
}

fn transport_dispatch(_: Vec<OsString>) {
    let _ = dispatch(TRANSPORT, None, transport);
}

fn dispatch(
    name: &str,
    update_request: Option<async_mpsc::Sender<()>>,
    run: impl FnOnce(Arc<AtomicBool>) -> Result<()>,
) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let on_event = stop.clone();
    let handle = service_control_handler::register(name, move |control| match control {
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        ServiceControl::Stop | ServiceControl::Shutdown => {
            on_event.store(true, Ordering::Release);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::UserEvent(code) if code.to_raw() == UPDATE_CONTROL => {
            match update_request.as_ref().map(|request| request.try_send(())) {
                Some(Ok(())) | Some(Err(async_mpsc::error::TrySendError::Full(()))) => {
                    ServiceControlHandlerResult::NoError
                }
                Some(Err(async_mpsc::error::TrySendError::Closed(()))) => {
                    ServiceControlHandlerResult::Other(ERROR_SERVICE_NOT_ACTIVE)
                }
                None => ServiceControlHandlerResult::NotImplemented,
            }
        }
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let mut status = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::ZERO,
        process_id: None,
    };
    handle.set_service_status(status.clone())?;
    let result = run(stop);
    status.current_state = ServiceState::Stopped;
    status.controls_accepted = ServiceControlAccept::empty();
    status.exit_code = ServiceExitCode::Win32(if result.is_ok() { 0 } else { 1 });
    handle.set_service_status(status)?;
    result
}

fn transport(stop: Arc<AtomicBool>) -> Result<()> {
    let directory = system_data()?;
    let owner = fs::read_to_string(directory.join("owner.sid"))?
        .trim()
        .to_owned();
    ensure!(
        owner.starts_with("S-1-")
            && owner
                .bytes()
                .skip(4)
                .all(|c| c.is_ascii_digit() || c == b'-'),
        "invalid Windows account identity"
    );
    let acl = format!("{}(A;;GA;;;BA)(A;;GRGW;;;{owner})", service_acl());
    let (send, mut incoming) = async_mpsc::channel(16);
    thread::spawn(move || {
        loop {
            let mut pipe = match server(ADMIN, &acl) {
                Ok(pipe) => pipe,
                Err(_) => {
                    thread::sleep(Duration::from_millis(350));
                    continue;
                }
            };
            let Ok(command) = read_message::<Management>(&mut pipe) else {
                continue;
            };
            let (reply, receive) = oneshot::channel();
            if send.blocking_send((command, reply)).is_err() {
                break;
            }
            if let Ok(value) = receive.blocking_recv() {
                let _ = write_message(&mut pipe, &value);
            }
        }
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let configuration = directory.join("hosting.json");
        let mut saved = fs::read(&configuration).ok().and_then(|data| serde_json::from_slice::<HostConfig>(&data).ok());
        let mut host: Option<Arc<Host>> = None;
        let mut heartbeat = tokio::time::interval(Duration::from_millis(400));
        let mut next_start = Instant::now();
        while !stop.load(Ordering::Acquire) {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if host.is_none() && Instant::now() >= next_start {
                        if let Some(config) = saved.clone() {
                            host = Host::start_backend(&directory, config, false, None, true).await.ok();
                            next_start = Instant::now() + Duration::from_secs(3);
                        }
                    }
                }
                Some((command, reply)) = incoming.recv() => {
                    let result: Result<Value> = async {
                        match command {
                            Management::Status => Ok(json!(host.as_ref().map(|host| host.status()))),
                            Management::Configure { config } => {
                                ensure!(host.is_none(), "stop sharing before editing its settings");
                                let created = Host::start_backend(&directory, config.clone(), false, None, true).await?;
                                if let Err(error) = replace(&configuration, &serde_json::to_vec(&config)?) {
                                    created.stop();
                                    return Err(error);
                                }
                                saved = Some(config);
                                let status = created.status();
                                host = Some(created);
                                Ok(json!(status))
                            }
                            Management::Stop => {
                                if configuration.exists() { fs::remove_file(&configuration)?; }
                                saved = None;
                                if let Some(host) = host.take() { host.stop(); }
                                Ok(Value::Null)
                            }
                            other => {
                                let host = host.as_ref().context("start sharing first")?;
                                match other {
                                    Management::Invite { role } => Ok(json!(host.invite(role)?)),
                                    Management::Select { id } => { host.select(&id)?; Ok(Value::Null) }
                                    Management::Revoke { id } => { host.revoke(&id)?; Ok(Value::Null) }
                                    _ => unreachable!(),
                                }
                            }
                        }
                    }.await;
                    let value = match result {
                        Ok(value) => ManagementReply { value, error: None },
                        Err(error) => ManagementReply { value: Value::Null, error: Some(format!("{error:#}")) },
                    };
                    let _ = reply.send(value);
                }
            }
        }
        if let Some(host) = host.take() { host.stop(); }
    });
    Ok(())
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn broker(stop: Arc<AtomicBool>, requests: async_mpsc::Receiver<()>) -> Result<()> {
    crate::updates::start(stop.clone(), requests);
    let mut process: Option<(u32, OwnedHandle)> = None;
    let mut last_problem = None;
    while !stop.load(Ordering::Acquire) {
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        if process.as_ref().is_some_and(|(session, handle)| {
            *session != console || unsafe { WaitForSingleObject(handle.0, 0) == WAIT_OBJECT_0 }
        }) {
            if let Some((session, old)) = process.take() {
                unsafe {
                    if session == console {
                        let mut code = 0;
                        let problem = if GetExitCodeProcess(old.0, &mut code) != 0 {
                            format!("console helper exited with Windows status 0x{code:08X}")
                        } else {
                            format!("could not read console helper exit status: {}", io::Error::last_os_error())
                        };
                        report_broker_problem(console, problem, &mut last_problem);
                    } else {
                        TerminateProcess(old.0, 0);
                    }
                }
            }
        }
        if console != u32::MAX && process.is_none() {
            match launch_console(console) {
                Ok(handle) => process = Some((console, handle)),
                Err(error) => report_broker_problem(console, format!("{error:#}"), &mut last_problem),
            }
        }
        thread::sleep(Duration::from_millis(800));
    }
    if let Some((_, process)) = process {
        unsafe {
            TerminateProcess(process.0, 0);
        }
    }
    Ok(())
}

fn report_broker_problem(session: u32, problem: String, last: &mut Option<(u32, String)>) {
    if last.as_ref().is_some_and(|(previous_session, previous)| {
        *previous_session == session && *previous == problem
    }) {
        return;
    }
    let message = wide(format!("Rill console session {session}: {problem}"));
    *last = Some((session, problem));
    report_local_event(BROKER, EVENTLOG_WARNING_TYPE, &message);
}

fn report_local_event(source: &str, level: u16, message: &[u16]) {
    unsafe {
        let source = RegisterEventSourceW(null(), wide(source).as_ptr());
        if !source.is_null() {
            ReportEventW(
                source,
                level,
                0,
                1,
                null_mut(),
                1,
                0,
                &message.as_ptr(),
                null(),
            );
            DeregisterEventSource(source);
        }
    }
}

pub(crate) fn report_update(message: &str, failed: bool) {
    let level = if failed { EVENTLOG_WARNING_TYPE } else { EVENTLOG_INFORMATION_TYPE };
    report_local_event(BROKER, level, &wide(format!("Rill update: {message}")));
}

fn record_capture_state(last: &mut Option<String>, level: u16, state: String) {
    if last.as_ref() != Some(&state) {
        report_local_event(TRANSPORT, level, &wide(format!("Rill capture IPC: {state}")));
        *last = Some(state);
    }
}

fn console_token(session: u32) -> Result<OwnedHandle> {
    unsafe {
        let mut handle = null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES,
            &mut handle,
        ) == 0
        {
            return Err(io::Error::last_os_error()).context("open the broker process token");
        }
        let owner = OwnedHandle(handle);
        if !token_is_system(owner.0).context("check the broker token identity")? {
            anyhow::bail!("console broker requires the installed system service");
        }
        let mut privilege = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        if LookupPrivilegeValueW(
            null(),
            wide("SeTcbPrivilege").as_ptr(),
            &mut privilege.Privileges[0].Luid,
        ) == 0
        {
            return Err(io::Error::last_os_error()).context("locate SeTcbPrivilege");
        }
        privilege.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        if AdjustTokenPrivileges(owner.0, 0, &privilege, 0, null_mut(), null_mut()) == 0 {
            return Err(io::Error::last_os_error()).context("enable SeTcbPrivilege");
        }
        if GetLastError() == ERROR_NOT_ALL_ASSIGNED {
            return Err(io::Error::from_raw_os_error(ERROR_NOT_ALL_ASSIGNED as i32))
                .context("the broker token does not hold SeTcbPrivilege");
        }
        let mut primary = null_mut();
        // The session update checks both adjustment rights on the duplicate.
        let rights = TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_QUERY
            | TOKEN_DUPLICATE;
        if DuplicateTokenEx(
            owner.0,
            rights,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        ) == 0
        {
            return Err(io::Error::last_os_error()).context("duplicate the console helper token");
        }
        let primary = OwnedHandle(primary);
        if SetTokenInformation(
            primary.0,
            TokenSessionId,
            &session as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error()).context("assign the token to the console session");
        }
        Ok(primary)
    }
}

fn launch_console(session: u32) -> Result<OwnedHandle> {
    let executable = std::env::current_exe().context("locate the installed broker executable")?;
    let path = wide(executable.as_os_str());
    let mut arguments = wide(format!("\"{}\" --console-helper", executable.display()));
    // Winlogon exists before any user has signed in. Worker threads attach to
    // whichever desktop Windows is currently displaying.
    let mut desktop = wide(r"WinSta0\Winlogon");
    let primary = console_token(session)?;
    unsafe {
        let mut startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop.as_mut_ptr(),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        if CreateProcessAsUserW(
            primary.0,
            path.as_ptr(),
            arguments.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &mut startup,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error()).context("launch the console helper");
        }
        CloseHandle(process.hThread);
        Ok(OwnedHandle(process.hProcess))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{ACL, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner};

    #[test]
    fn helper_pipe_descriptor_sets_system_owner_without_changing_access() {
        fn descriptor(sddl: &str) -> PSECURITY_DESCRIPTOR {
            let mut descriptor = null_mut();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide(sddl).as_ptr(),
                    1,
                    &mut descriptor,
                    null_mut(),
                )
            };
            assert_ne!(ok, 0);
            descriptor
        }

        unsafe fn dacl_bytes(descriptor: PSECURITY_DESCRIPTOR) -> Vec<u8> {
            let mut present = 0;
            let mut defaulted = 0;
            let mut acl: *mut ACL = null_mut();
            unsafe {
                assert_ne!(
                    GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted),
                    0
                );
                assert_ne!(present, 0);
                assert!(!acl.is_null());
                std::slice::from_raw_parts(acl.cast(), usize::from((*acl).AclSize)).to_vec()
            }
        }

        let base = descriptor(&service_acl());
        let helper = descriptor(&helper_pipe_acl());
        let mut owner = null_mut();
        let mut defaulted = 0;
        unsafe {
            assert_ne!(GetSecurityDescriptorOwner(helper, &mut owner, &mut defaulted), 0);
            assert!(!owner.is_null());
            assert_ne!(IsWellKnownSid(owner, WinLocalSystemSid), 0);
            assert_eq!(dacl_bytes(helper), dacl_bytes(base));
            LocalFree(helper);
            LocalFree(base);
        }
    }

    #[test]
    fn idle_capture_reply_includes_catalog_without_an_image() {
        let screen = Screen::start(true);
        let deadline = Instant::now() + Duration::from_secs(2);
        while screen.displays.borrow().is_empty() {
            assert!(Instant::now() < deadline, "synthetic catalog did not initialize");
            thread::sleep(Duration::from_millis(10));
        }
        screen.input_paused.store(true, Ordering::Relaxed);
        let (reply, frame) = display_reply(&screen, false, None);
        assert!(!reply.displays.is_empty());
        assert!(reply.requested.is_some());
        assert!(reply.image.is_none() && frame.is_none());
        assert!(reply.input_paused);
        assert_eq!(screen.viewers.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn empty_capture_poll_preserves_only_a_recent_frame_of_the_same_selection() {
        let frame = Frame {
            geometry: Geometry { left: 0, top: 0, width: 2, height: 2, revision: 1, source: 7 },
            pixels: Arc::new(image::RgbImage::new(2, 2)),
            damage: None,
            captured: Instant::now(),
            cursor: None,
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
        };
        assert!(keep_frame_during_poll_gap(Some(&frame), true, 7, 7, true));
        assert!(!keep_frame_during_poll_gap(Some(&frame), false, 7, 7, true));
        assert!(!keep_frame_during_poll_gap(Some(&frame), true, 7, 8, true));
        assert!(!keep_frame_during_poll_gap(Some(&frame), true, 8, 8, true));
        assert!(!keep_frame_during_poll_gap(Some(&frame), true, 7, 7, false));
        let expired = Frame { captured: Instant::now() - Duration::from_secs(1), ..frame };
        assert!(!keep_frame_during_poll_gap(Some(&expired), true, 7, 7, true));
    }

    #[test]
    fn console_input_requires_a_frame_from_the_current_desktop() {
        let default: Arc<[u16]> = "Default".encode_utf16().collect();
        let winlogon: Arc<[u16]> = "Winlogon".encode_utf16().collect();
        let display = Geometry { left: 0, top: 0, width: 2, height: 2, revision: 1, source: 7 };
        let frame = Frame {
            geometry: display,
            console_desktop: Some(winlogon.clone()),
            pixels: Arc::new(image::RgbImage::new(2, 2)),
            damage: None,
            captured: Instant::now(),
            cursor: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
        };
        assert_eq!(validate_console_input(Some(&frame), display, &winlogon), Ok(()));
        assert_eq!(validate_console_input(Some(&frame), display, &default), Err(InputResult::DisplayChanged));
        let previous = Geometry { revision: 0, ..display };
        assert_eq!(validate_console_input(Some(&frame), previous, &winlogon), Err(InputResult::DisplayChanged));
        assert_eq!(validate_console_input(None, display, &winlogon), Err(InputResult::CaptureUnavailable));
    }

    #[test]
    fn console_input_receipt_preserves_the_rejection_reason() -> Result<()> {
        let name = format!(r"\\.\pipe\Rill.Input.Result.Test.{}", std::process::id());
        let acl = format!("D:P(A;;GA;;;{})", current_user()?);
        let name_for_server = name.clone();
        let (received, wait) = mpsc::channel();
        let sender = thread::spawn(move || -> Result<()> {
            let mut pipe = server(&name_for_server, &acl)?;
            write_message(&mut pipe, &InputResult::CaptureUnavailable)?;
            wait.recv_timeout(Duration::from_secs(2))?;
            Ok(())
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut pipe = loop {
            match OpenOptions::new().read(true).write(true).open(&name) {
                Ok(pipe) => break pipe,
                Err(error) if Instant::now() >= deadline => return Err(error.into()),
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        };
        let result = read_input_result(&mut pipe);
        received.send(())?;
        sender.join().expect("receipt thread panicked")?;
        assert_eq!(result?, InputResult::CaptureUnavailable);
        Ok(())
    }

    #[test]
    #[ignore = "requires an isolated Windows LocalSystem process and an active console session"]
    fn duplicated_broker_token_can_move_to_console_session() -> Result<()> {
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        ensure!(session != 0 && session != u32::MAX, "no active console session");
        let token = console_token(session)?;
        let mut actual = u32::MAX;
        let mut size = 0;
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenSessionId,
                (&mut actual as *mut u32).cast(),
                size_of::<u32>() as u32,
                &mut size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error()).context("read the duplicate token session");
        }
        assert_eq!(actual, session);
        Ok(())
    }
}

fn token_user(token: HANDLE) -> Result<Vec<usize>> {
    unsafe {
        let mut size = 0;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut size);
        ensure!(size > 0 && size <= 4096, "invalid Windows token");
        let mut aligned = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token,
            TokenUser,
            aligned.as_mut_ptr().cast(),
            size,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(aligned)
    }
}

fn token_is_system(token: HANDLE) -> Result<bool> {
    let aligned = token_user(token)?;
    unsafe {
        let user = aligned.as_ptr().cast::<TOKEN_USER>();
        Ok(IsWellKnownSid((*user).User.Sid, WinLocalSystemSid) != 0)
    }
}

#[derive(Deserialize, Serialize)]
struct CaptureRequest {
    on: bool,
    display: u64,
    #[serde(default)]
    known_image: Option<(Geometry, u64)>,
}

#[derive(Deserialize, Serialize)]
struct DisplayReply {
    displays: Vec<Display>,
    image: Option<ImageInfo>,
    #[serde(default)]
    requested: Option<u64>,
    #[serde(default)]
    input_paused: bool,
}

#[derive(Deserialize, Serialize)]
struct ImageInfo {
    #[serde(default)]
    reused: bool,
    #[serde(default)]
    damage: Option<crate::screen::Damage>,
    display: Geometry,
    cursor: Option<(f32, f32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor_shape: Option<CursorShape>,
    activity: Option<(f32, f32)>,
    #[serde(default)]
    focused_window: Option<crate::screen::Region>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum InputDelivery {
    Release,
    Apply { event: Input, display: Geometry },
    Click { x: f32, y: f32, button: u8, display: Geometry },
    Text { text: String, display: Geometry },
}

pub fn run_console_helper() -> Result<()> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let token = OwnedHandle(token);
        let mut session = u32::MAX;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
        ensure!(
            token_is_system(token.0)? && session != 0 && session == WTSGetActiveConsoleSessionId(),
            "the console helper requires the installed system broker"
        );
    }
    let screen = Arc::new(Screen::start_console());
    let input_screen = screen.clone();
    thread::spawn(move || serve_input(input_screen));
    let acl = helper_pipe_acl();
    loop {
        let mut pipe = match server(FRAMES, &acl) {
            Ok(pipe) => pipe,
            Err(_) => {
                thread::sleep(Duration::from_millis(350));
                continue;
            }
        };
        let _ = serve_frames(&mut pipe, &screen);
        screen.viewers.store(0, Ordering::Relaxed);
    }
}

fn serve_frames(pipe: &mut File, screen: &Screen) -> Result<()> {
    let mut incoming = None;
    let mut desktop_checked = None;
    loop {
        let next: CaptureRequest = read_message(pipe)?;
        if incoming != Some(next.display) {
            screen.selected.store(next.display, Ordering::Release);
            incoming = Some(next.display);
        }
        screen
            .viewers
            .store(usize::from(next.on), Ordering::Relaxed);
        if !next.on {
            desktop_checked = None;
        } else if desktop_checked.is_none_or(|checked: Instant| checked.elapsed() >= Duration::from_millis(250)) {
            let ready = InputDesktop::open().is_ok_and(|desktop| {
                screen.current().is_some_and(|frame| desktop.matches_frame(&frame))
                    && desktop.is_active()
            });
            screen.input_paused.store(!ready, Ordering::Relaxed);
            desktop_checked = Some(Instant::now());
        }
        let (reply, payload) = display_reply(screen, next.on, next.known_image);
        write_message(pipe, &reply)?;
        if let Some(frame) = payload {
            pipe.write_all(frame.pixels.as_raw())?;
        }
    }
}

fn display_reply(
    screen: &Screen,
    active: bool,
    known_image: Option<(Geometry, u64)>,
) -> (DisplayReply, Option<Arc<Frame>>) {
    let frame = screen
        .current()
        .filter(|frame| active && frame.captured.elapsed().as_millis() < 500);
    let reused = frame.as_ref().is_some_and(|f| {
        f.damage
            .as_ref()
            .is_some_and(|d| known_image == Some((f.geometry, d.serial)))
    });
    let metadata = DisplayReply {
        displays: screen.displays.borrow().clone(),
        requested: Some(screen.selected.load(Ordering::Acquire)),
        input_paused: screen.input_paused.load(Ordering::Relaxed) || (active && frame.is_none()),
        image: frame.as_ref().map(|frame| ImageInfo {
            reused,
            damage: frame.damage.clone(),
            display: frame.geometry,
            cursor: frame.cursor,
            cursor_shape: frame.cursor_shape.as_deref().cloned(),
            activity: frame.activity,
            focused_window: frame.focused_window,
        }),
    };
    (metadata, frame.filter(|_| !reused))
}

fn serve_input(screen: Arc<Screen>) {
    let acl = helper_pipe_acl();
    let mut last_problem = None;
    loop {
        let mut pipe = match server(INPUT, &acl) {
            Ok(pipe) => pipe,
            Err(_) => {
                thread::sleep(Duration::from_millis(350));
                continue;
            }
        };
        let mut held = HeldInput::default();
        let mut release_pending = false;
        while let Ok(message) = read_message::<InputDelivery>(&mut pipe) {
            let confirmed = matches!(&message, InputDelivery::Text { .. } | InputDelivery::Click { .. });
            let result = with_input_desktop(|desktop| {
                if std::mem::take(&mut release_pending) {
                    held.release();
                }
                let validate = |display| {
                    validate_console_input(screen.current().as_deref(), display, &desktop.name)
                };
                match message {
                    InputDelivery::Release => {
                        held.release();
                        InputResult::Applied
                    }
                    InputDelivery::Apply { event, display } => {
                        if validate(display).is_ok() {
                            held.apply(event, display, false);
                        }
                        InputResult::Applied
                    }
                    InputDelivery::Text { text, display } => match validate(display) {
                        Ok(()) => held.apply_text(text, display, false).try_recv().unwrap_or(InputResult::InputUnavailable),
                        Err(failure) => failure,
                    },
                    InputDelivery::Click { x, y, button, display } => match validate(display) {
                        Ok(()) => held.apply_click(x, y, button, display, false).try_recv().unwrap_or(InputResult::InputUnavailable),
                        Err(failure) => failure,
                    },
                }
            });
            release_pending = result.is_err();
            if confirmed {
                let receipt = match result {
                    Ok(result) => {
                        let problem = (result != InputResult::Applied).then(|| format!("{result:?}"));
                        record_input_problem(BROKER, &mut last_problem, problem);
                        result
                    }
                    Err(error) => {
                        record_input_problem(BROKER, &mut last_problem, Some(format!("{error:#}")));
                        InputResult::DesktopUnavailable
                    }
                };
                if write_message(&mut pipe, &receipt).is_err() {
                    break;
                }
            }
        }
        let _ = with_input_desktop(|_| held.release());
    }
}

fn record_input_problem(source: &str, last: &mut Option<String>, problem: Option<String>) {
    if *last != problem {
        if let Some(reason) = &problem {
            report_local_event(source, EVENTLOG_WARNING_TYPE, &wide(format!("Rill input: {reason}")));
        }
        *last = problem;
    }
}

fn validate_console_input(
    frame: Option<&Frame>,
    display: Geometry,
    desktop: &[u16],
) -> std::result::Result<(), InputResult> {
    let Some(frame) = frame.filter(|frame| frame.captured.elapsed() < Duration::from_secs(1)) else {
        return Err(InputResult::CaptureUnavailable);
    };
    if frame.geometry != display || frame.console_desktop.as_deref() != Some(desktop) {
        return Err(InputResult::DisplayChanged);
    }
    Ok(())
}

fn with_input_desktop<T>(apply: impl FnOnce(&InputDesktop) -> T) -> Result<T> {
    let desktop = InputDesktop::open()?;
    let _attachment = desktop.attach()?;
    ensure!(desktop.is_active(), "Windows switched desktops before input arrived");
    Ok(apply(&desktop))
}

pub(crate) struct InputDesktop {
    handle: HDESK,
    session: u32,
    pub(crate) name: Arc<[u16]>,
}

impl InputDesktop {
    pub(crate) fn open() -> Result<Self> {
        // The console helper runs in the active physical Windows session on WinSta0.
        let mut session = u32::MAX;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
            return Err(io::Error::last_os_error()).context("get the console helper session");
        }
        let handle = unsafe {
            OpenInputDesktop(0, 0, DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS | DESKTOP_JOURNALPLAYBACK)
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error()).context("open the active Windows desktop");
        }
        let mut desktop = Self { handle, session, name: Arc::default() };
        let mut name = [0u16; 256];
        let mut needed = 0;
        if unsafe { GetUserObjectInformationW(handle, UOI_NAME, name.as_mut_ptr().cast(),
            size_of_val(&name) as u32, &mut needed) } == 0 {
            return Err(io::Error::last_os_error()).context("read the active Windows desktop name");
        }
        let name = name.split(|&unit| unit == 0).next().unwrap_or_default();
        ensure!(!name.is_empty(), "Windows returned an unnamed input desktop");
        desktop.name = Arc::from(name);
        Ok(desktop)
    }

    pub(crate) fn attach(&self) -> Result<DesktopAttachment<'_>> {
        let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        if current.is_null() {
            return Err(io::Error::last_os_error()).context("get the thread desktop");
        }
        if unsafe { SetThreadDesktop(self.handle) } == 0 {
            return Err(io::Error::last_os_error()).context("attach to the active Windows desktop");
        }
        Ok(DesktopAttachment { current, _desktop: self })
    }

    pub(crate) fn is_active(&self) -> bool {
        let mut active = 0i32;
        let mut needed = 0;
        let read = unsafe {
            GetUserObjectInformationW(self.handle, UOI_IO, (&mut active as *mut i32).cast(),
                size_of::<i32>() as u32, &mut needed)
        };
        read != 0 && active != 0 && self.session == unsafe { WTSGetActiveConsoleSessionId() }
    }

    fn matches_frame(&self, frame: &Frame) -> bool {
        frame.console_desktop.as_deref() == Some(self.name.as_ref())
    }
}

impl Drop for InputDesktop {
    fn drop(&mut self) {
        unsafe { CloseDesktop(self.handle) };
    }
}

pub(crate) struct DesktopAttachment<'a> {
    current: HDESK,
    _desktop: &'a InputDesktop,
}

impl Drop for DesktopAttachment<'_> {
    fn drop(&mut self) {
        unsafe { SetThreadDesktop(self.current) };
    }
}

pub(crate) fn receive_frames(
    frames: watch::Sender<Option<Arc<Frame>>>,
    displays: watch::Sender<Vec<Display>>,
    stop: Arc<AtomicBool>,
    viewers: Arc<AtomicUsize>,
    selected: Arc<AtomicU64>,
    input_paused: Arc<AtomicBool>,
) {
    let mut state = None;
    while !stop.load(Ordering::Acquire) {
        let connection = client(FRAMES, WinLocalSystemSid);
        if let Err(error) = &connection {
            record_capture_state(&mut state, EVENTLOG_WARNING_TYPE, format!("{error:#}"));
        }
        if let Ok(mut pipe) = connection {
            let read = || -> Result<()> {
                let mut previous: Option<Arc<Frame>> = None;
                while !stop.load(Ordering::Acquire) {
                    let active = viewers.load(Ordering::Relaxed) > 0;
                    let requested = selected.load(Ordering::Acquire);
                    write_message(
                        &mut pipe,
                        &CaptureRequest {
                            known_image: previous
                                .as_ref()
                                .and_then(|f| f.damage.as_ref().map(|d| (f.geometry, d.serial))),
                            on: active,
                            display: requested,
                        },
                    )
                    .context("send capture request")?;
                    let data: DisplayReply =
                        read_message(&mut pipe).context("read display catalog reply")?;
                    if active {
                        input_paused.store(data.input_paused, Ordering::Relaxed);
                    }
                    if !active {
                        let monitor_count =
                            data.displays.iter().filter(|display| display.id != "all").count();
                        let has_all = data.displays.iter().any(|display| display.id == "all");
                        record_capture_state(
                            &mut state,
                            EVENTLOG_INFORMATION_TYPE,
                            format!("authenticated idle reply: monitors={monitor_count}, all={has_all}"),
                        );
                    }
                    if let Some(fallback) = data.requested {
                        let _ = selected.compare_exchange(
                            requested,
                            fallback,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    let keep_previous = data.image.is_none()
                        && keep_frame_during_poll_gap(
                            previous.as_deref(),
                            active && viewers.load(Ordering::Relaxed) > 0,
                            requested,
                            selected.load(Ordering::Acquire),
                            displays.borrow().as_slice() == data.displays.as_slice(),
                        );
                    crate::screen::publish_displays(&displays, data.displays);
                    if let Some(info) = data.image {
                        let (width, height) = (info.display.width, info.display.height);
                        ensure!(
                            width > 0 && height > 0 && width <= 8192 && height <= 8192,
                            "invalid capture size"
                        );
                        let pixels = if info.reused {
                            let last = previous
                                .as_ref()
                                .filter(|f| {
                                    f.geometry == info.display
                                        && info
                                            .damage
                                            .as_ref()
                                            .zip(f.damage.as_ref())
                                            .is_some_and(|(a, b)| a.serial == b.serial)
                                })
                                .context("missing capture reference")?;
                            last.pixels.clone()
                        } else {
                            let mut data = vec![0; width as usize * height as usize * 3];
                            pipe.read_exact(&mut data)?;
                            Arc::new(
                                image::ImageBuffer::from_raw(width, height, data)
                                    .context("invalid capture")?,
                            )
                        };
                        previous = Some(Arc::new(Frame {
                            geometry: info.display,
                            pixels,
                            damage: info.damage,
                            captured: Instant::now(),
                            cursor: info.cursor,
                            console_desktop: None,
                            cursor_shape: info.cursor_shape.map(Arc::new),
                            activity: info.activity,
                            focused_window: info.focused_window,
                        }));
                        frames.send_replace(previous.clone());
                    } else if !keep_previous {
                        previous = None;
                        frames.send_replace(None);
                    }
                    thread::sleep(Duration::from_millis(if active { 25 } else { 220 }));
                }
                Ok(())
            };
            let mut read = read;
            if let Err(error) = read() {
                record_capture_state(&mut state, EVENTLOG_WARNING_TYPE, format!("{error:#}"));
            }
        }
        frames.send_replace(None);
        crate::screen::publish_displays(&displays, Vec::new());
        thread::sleep(Duration::from_millis(260));
    }
}

fn keep_frame_during_poll_gap(
    previous: Option<&Frame>,
    active: bool,
    requested: u64,
    selected: u64,
    same_catalog: bool,
) -> bool {
    // Keep the original timestamp. The helper still validates the live capture
    // before applying an input, and a source or topology change invalidates it.
    active && requested == selected && same_catalog && previous.is_some_and(|frame| {
        frame.geometry.matches_selection(selected)
            && frame.captured.elapsed() < Duration::from_millis(750)
    })
}

struct QueuedInput {
    revision: u64,
    delivery: InputDelivery,
    reply: Option<oneshot::Sender<InputResult>>,
}

fn read_input_result(pipe: &mut File) -> Result<InputResult> {
    let deadline = Instant::now() + Duration::from_millis(650);
    loop {
        let mut prefix = [0u8; 4];
        let mut read = 0;
        let mut available = 0;
        if unsafe { PeekNamedPipe(pipe.as_raw_handle(), prefix.as_mut_ptr().cast(), prefix.len() as u32,
                &mut read, &mut available, null_mut()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        if read >= 4 {
            let size = u32::from_le_bytes(prefix[..4].try_into().unwrap());
            ensure!((1..=64).contains(&size), "invalid input receipt");
            if available >= 4 + size {
                return read_message(pipe);
            }
        }
        ensure!(Instant::now() < deadline, "input receipt expired");
        thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) struct InputProxy {
    send: mpsc::SyncSender<QueuedInput>,
    generation: Arc<AtomicU64>,
}

impl InputProxy {
    pub fn start() -> Self {
        let (send, receive) = mpsc::sync_channel::<QueuedInput>(48);
        let generation = Arc::new(AtomicU64::new(0));
        let worker = generation.clone();
        thread::spawn(move || {
            let mut connection = None;
            let mut sent = 0;
            let mut last_problem = None;
            loop {
                let next = match receive.recv_timeout(Duration::from_millis(80)) {
                    Ok(value) => Some(value),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let current = worker.load(Ordering::Acquire);
                if current != sent {
                    if let Some(pipe) = connection.as_mut() {
                        if write_message(pipe, &InputDelivery::Release).is_err() {
                            connection = None;
                        }
                    }
                    sent = current;
                }
                if let Some(action) = next.filter(|action| action.revision == current) {
                    let result = (|| {
                        if connection.is_none() {
                            connection = Some(client(INPUT, WinLocalSystemSid)?);
                        }
                        let pipe = connection.as_mut().unwrap();
                        write_message(pipe, &action.delivery).context("send input to the console helper")?;
                        if action.reply.is_some() {
                            read_input_result(pipe).context("read the console input receipt")
                        } else {
                            Ok(InputResult::Applied)
                        }
                    })();
                    if result.is_err() {
                        connection = None;
                    }
                    if let Some(reply) = action.reply {
                        let problem = result.as_ref().err().map(|error| format!("{error:#}"));
                        record_input_problem(TRANSPORT, &mut last_problem, problem);
                        let _ = reply.send(result.unwrap_or(InputResult::InputUnavailable));
                    }
                }
            }
        });
        Self { send, generation }
    }

    pub fn reset(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn send(&self, event: Input, display: Geometry) {
        self.queue(InputDelivery::Apply { event, display }, None);
    }

    pub fn text(&self, text: String, display: Geometry, reply: oneshot::Sender<InputResult>) {
        self.queue(InputDelivery::Text { text, display }, Some(reply));
    }

    pub fn click(&self, x: f32, y: f32, button: u8, display: Geometry, reply: oneshot::Sender<InputResult>) {
        self.queue(InputDelivery::Click { x, y, button, display }, Some(reply));
    }

    fn queue(&self, delivery: InputDelivery, reply: Option<oneshot::Sender<InputResult>>) {
        let revision = self.generation.load(Ordering::Acquire);
        if self.send.try_send(QueuedInput { revision, delivery, reply }).is_err() {
            self.reset();
        }
    }
}
