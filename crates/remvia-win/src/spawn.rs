//! Startet Prozesse mit einem fremden Token (SYSTEM in einer anderen
//! Sitzung oder als angemeldeter Benutzer) und verbindet sie über Pipes.
//!
//! Der Kindprozess bekommt die Client-Enden zweier Named Pipes als stdin
//! und stdout – getrennt, denn auf einem synchronen Handle wartet ein
//! Schreibzugriff, bis ein laufender Lesezugriff fertig ist. Die Pipes haben
//! zufällige Namen, nur eine Instanz und sind schon verbunden, bevor das
//! Kind startet; niemand sonst kann sich einklinken. Vererbt werden nur
//! diese Handles (Handle-Liste), und vererbbar sind sie nur für die Dauer
//! des Starts.
//!
//! Helfer (SYSTEM) laufen in einem Job-Objekt, das sie beim Verwerfen von
//! [`Child`] beendet. Fenster (als Benutzer) nicht: Was sie starten (Viewer,
//! Installer eines Updates), muss weiterlaufen dürfen; beendet wird nur der
//! Fenster-Prozess selbst.

use std::{
    ffi::{c_void, OsStr},
    os::windows::{ffi::OsStrExt, io::OwnedHandle},
    path::Path,
};

use anyhow::{bail, Context, Result};
use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};
use windows::{
    core::{HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            SetHandleInformation, GENERIC_READ, GENERIC_WRITE, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
            Threading::{
                CreateProcessAsUserW, DeleteProcThreadAttributeList, GetExitCodeProcess,
                InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
                WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
                EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
            },
        },
    },
};

use crate::{
    security::SecurityAttributes,
    token::{own, raw},
};

/// Nur SYSTEM darf die Pipes öffnen; das Kind bekommt seine Enden vererbt.
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)";

/// Laufender Kindprozess. Wird beim Verwerfen beendet (Helfer samt
/// Kindprozessen über das Job-Objekt, Fenster nur selbst).
pub struct Child {
    process: OwnedHandle,
    // Schließen beendet den Prozess (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE).
    _job: Option<OwnedHandle>,
    pub pid: u32,
}

impl Child {
    /// Wartet auf das Ende und liefert den Exit-Code.
    pub async fn wait(&self) -> Result<u32> {
        let process = self.process.try_clone()?;
        tokio::task::spawn_blocking(move || unsafe {
            if WaitForSingleObject(raw(&process), INFINITE) != WAIT_OBJECT_0 {
                bail!("WaitForSingleObject fehlgeschlagen");
            }
            let mut code = 0u32;
            GetExitCodeProcess(raw(&process), &mut code)?;
            Ok(code)
        })
        .await?
    }

    pub fn kill(&self) {
        let _ = unsafe { TerminateProcess(raw(&self.process), 1) };
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self._job.is_none() {
            self.kill();
        }
    }
}

/// Kind mit Pipes zu stdin (wir schreiben) und stdout (wir lesen).
pub struct Spawned {
    pub child: Child,
    pub stdin: NamedPipeServer,
    pub stdout: NamedPipeServer,
}

/// Startet `exe args…` mit `token` auf `winsta0\default` der Sitzung des
/// Tokens. `user`: Prozess als angemeldeter Benutzer (dessen Umgebung, kein
/// Job-Objekt); sonst Helfer als SYSTEM.
pub async fn spawn_as(token: &OwnedHandle, exe: &Path, args: &[&str], user: bool) -> Result<Spawned> {
    // Kind liest stdin: Server schreibt, Client liest.
    let (stdin, stdin_client) = open_pipe(false, GENERIC_READ.0)?;
    // Kind schreibt stdout: Server liest, Client schreibt.
    let (stdout, stdout_client) = open_pipe(true, GENERIC_WRITE.0)?;
    let null = unsafe {
        CreateFileW(
            &HSTRING::from("NUL"),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        )
    }
    .context("NUL öffnen")?;
    let null = unsafe { own(null) };
    stdin.connect().await.context("Pipe verbinden")?;
    stdout.connect().await.context("Pipe verbinden")?;
    let child = create_process(
        token,
        exe,
        args,
        user,
        [raw(&stdin_client), raw(&stdout_client), raw(&null)],
    )?;
    // Die Client-Enden gehören jetzt dem Kind; unsere Kopien schließen,
    // damit wir sein Ende als Dateiende sehen.
    drop((stdin_client, stdout_client, null));
    Ok(Spawned { child, stdin, stdout })
}

/// Pipe-Server in einer Richtung (asynchron) und das passende Client-Ende
/// (synchron, das Kind liest bzw. schreibt blockierend; nicht vererbbar,
/// bis [`create_process`] es kurz freigibt).
fn open_pipe(inbound: bool, client_access: u32) -> Result<(NamedPipeServer, OwnedHandle)> {
    let name = format!(r"\\.\pipe\remvia-{}-{:016x}", std::process::id(), random_u64());
    let mut sa = SecurityAttributes::from_sddl(PIPE_SDDL, false)?;
    // SAFETY: `sa` lebt bis nach dem Aufruf.
    let server = unsafe {
        ServerOptions::new()
            .access_inbound(inbound)
            .access_outbound(!inbound)
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .pipe_mode(PipeMode::Byte)
            .create_with_security_attributes_raw(&name, sa.as_mut_ptr() as *mut c_void)
    }
    .with_context(|| format!("Pipe {name} anlegen"))?;
    let client = unsafe {
        CreateFileW(
            &HSTRING::from(name.as_str()),
            client_access,
            Default::default(),
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        )
    }
    .context("Pipe-Client öffnen")?;
    Ok((server, unsafe { own(client) }))
}

/// `handles`: stdin, stdout, stderr des Kindes.
fn create_process(token: &OwnedHandle, exe: &Path, args: &[&str], user: bool, handles: [HANDLE; 3]) -> Result<Child> {
    let mut cmdline = quote(exe.as_os_str());
    for a in args {
        cmdline.push(' ' as u16);
        cmdline.extend(quote(OsStr::new(a)));
    }
    cmdline.push(0);
    let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain(Some(0)).collect();
    let dir = exe.parent().map(|d| HSTRING::from(d.as_os_str()));

    unsafe {
        // Handle-Liste: nur diese Handles erbt das Kind.
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST(std::ptr::null_mut()), 1, 0, &mut size);
        let mut buf = vec![0u8; size];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(list, 1, 0, &mut size).context("InitializeProcThreadAttributeList")?;
        let _list_guard = AttrList(list);
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr() as *const c_void),
            std::mem::size_of_val(&handles),
            None,
            None,
        )
        .context("UpdateProcThreadAttribute")?;

        let mut env: *mut c_void = std::ptr::null_mut();
        if user {
            CreateEnvironmentBlock(&mut env, raw(token), false).context("CreateEnvironmentBlock")?;
        }
        let _env_guard = EnvBlock(env);

        let si = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: handles[0],
                hStdOutput: handles[1],
                hStdError: handles[2],
                ..Default::default()
            },
            lpAttributeList: list,
        };
        let mut flags = CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT;
        if user {
            flags |= CREATE_UNICODE_ENVIRONMENT;
        }
        // Nur für den Start vererbbar, damit parallel gestartete andere
        // Prozesse (std::process erbt alles Vererbbare) sie nicht abgreifen.
        for h in handles {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT).context("SetHandleInformation")?;
        }
        let mut pi = PROCESS_INFORMATION::default();
        let res = CreateProcessAsUserW(
            raw(token),
            PCWSTR::null(),
            PWSTR(cmdline.as_mut_ptr()),
            None,
            None,
            true,
            flags,
            (!env.is_null()).then_some(env as *const c_void),
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si.StartupInfo,
            &mut pi,
        );
        for h in handles {
            let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
        }
        res.with_context(|| format!("{} starten", exe.display()))?;
        let process = own(pi.hProcess);
        let thread = own(pi.hThread);

        let job = if user {
            None
        } else {
            let job = new_job().and_then(|job| {
                AssignProcessToJobObject(raw(&job), raw(&process)).context("AssignProcessToJobObject")?;
                Ok(job)
            });
            match job {
                Ok(j) => Some(j),
                Err(e) => {
                    let _ = TerminateProcess(raw(&process), 1);
                    return Err(e);
                }
            }
        };
        ResumeThread(raw(&thread));
        Ok(Child { process, _job: job, pid: pi.dwProcessId })
    }
}

fn new_job() -> Result<OwnedHandle> {
    unsafe {
        let job = own(CreateJobObjectW(None, PCWSTR::null()).context("CreateJobObjectW")?);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const c_void,
            std::mem::size_of_val(&info) as u32,
        )
        .context("SetInformationJobObject")?;
        Ok(job)
    }
}

struct AttrList(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for AttrList {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0) };
    }
}

struct EnvBlock(*mut c_void);
impl Drop for EnvBlock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { DestroyEnvironmentBlock(self.0) };
        }
    }
}

/// Zufallszahl für den Pipe-Namen (Schutz kommt von DACL und einer
/// einzigen, sofort verbundenen Instanz, nicht vom Namen).
fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish()
}

/// Ein Argument nach den Regeln von `CommandLineToArgvW` quoten.
fn quote(arg: &OsStr) -> Vec<u16> {
    let wide: Vec<u16> = arg.encode_wide().collect();
    let needs = wide.is_empty() || wide.iter().any(|&c| c == ' ' as u16 || c == '\t' as u16 || c == '"' as u16);
    if !needs {
        return wide;
    }
    let mut out = vec!['"' as u16];
    let mut backslashes = 0;
    for &c in &wide {
        if c == '\\' as u16 {
            backslashes += 1;
            continue;
        }
        if c == '"' as u16 {
            out.extend(std::iter::repeat_n('\\' as u16, backslashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n('\\' as u16, backslashes));
        }
        backslashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\' as u16, backslashes * 2));
    out.push('"' as u16);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> String {
        String::from_utf16(&quote(OsStr::new(s))).unwrap()
    }

    #[test]
    fn quoting() {
        assert_eq!(q("helper"), "helper");
        assert_eq!(q(r"C:\Program Files\Remvia\remvia-agent.exe"), r#""C:\Program Files\Remvia\remvia-agent.exe""#);
        assert_eq!(q(r#"a"b"#), r#""a\"b""#);
        assert_eq!(q(r"a b\"), r#""a b\\""#);
        assert_eq!(q(""), r#""""#);
    }
}
