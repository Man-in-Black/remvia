//! Windows-Dienst „Remvia“: einrichten, entfernen, ausführen.

use std::{
    ffi::{OsStr, OsString},
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use tokio::sync::{mpsc, watch};
use tracing::{error, info};
use windows_service::{
    define_windows_service,
    service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept, ServiceErrorControl,
        ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
        ServiceState, ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

pub const NAME: &str = "Remvia";
const DISPLAY_NAME: &str = "Remvia";
const DESCRIPTION: &str = "Fernwartung mit Remvia: Zugriff auch auf Sperr- und Anmeldebildschirm.";
/// Argument, mit dem der Dienst das Programm startet.
pub const RUN_ARGS: [&str; 2] = ["service", "run"];

/// Was der Dienst zur Laufzeit bekommt.
pub struct ServiceContext {
    /// Wird `true`, wenn Windows den Dienst stoppt.
    pub stop: watch::Receiver<bool>,
    /// Meldet Sitzungswechsel (An-/Abmelden, Sperren, Benutzerwechsel).
    pub session_changes: mpsc::UnboundedReceiver<()>,
}

type ServiceMain = fn(ServiceContext) -> Result<()>;
static MAIN: OnceLock<ServiceMain> = OnceLock::new();

/// Übergibt an den Dienst-Steuermanager und ruft `main` im Dienst-Thread
/// auf. Kehrt zurück, wenn der Dienst beendet ist. Nur aufrufen, wenn das
/// Programm als Dienst gestartet wurde.
pub fn run(main: ServiceMain) -> Result<()> {
    let _ = MAIN.set(main);
    service_dispatcher::start(NAME, ffi_service_main).context("Dienst-Steuerung (nicht als Dienst gestartet?)")
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run_inner() {
        error!("Dienst: {e:#}");
    }
}

fn status(state: ServiceState, accept: ServiceControlAccept, exit: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(exit),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    }
}

fn run_inner() -> Result<()> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let (sess_tx, sess_rx) = mpsc::unbounded_channel();
    let handler = move |ev| match ev {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            stop_tx.send_replace(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::SessionChange(_) => {
            let _ = sess_tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let handle = service_control_handler::register(NAME, handler)?;
    handle.set_service_status(status(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN | ServiceControlAccept::SESSION_CHANGE,
        0,
    ))?;

    let main = *MAIN.get().context("Dienst ohne Einstiegspunkt")?;
    let res = main(ServiceContext { stop: stop_rx, session_changes: sess_rx });
    if let Err(e) = &res {
        error!("Dienst beendet: {e:#}");
    }
    handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), u32::from(res.is_err())))?;
    Ok(())
}

fn manager(access: ServiceManagerAccess) -> Result<ServiceManager> {
    ServiceManager::local_computer(None::<&str>, access).context("Dienstverwaltung öffnen (Administratorrechte nötig)")
}

/// Richtet den Dienst ein (oder aktualisiert Programmpfad und Einstellungen)
/// und startet ihn.
pub fn install(exe: &Path) -> Result<()> {
    let mgr = manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_path_buf(),
        launch_arguments: RUN_ARGS.iter().map(OsString::from).collect(),
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::QUERY_CONFIG;
    let service = match mgr.open_service(NAME, access) {
        Ok(s) => {
            s.change_config(&info).context("Dienst aktualisieren")?;
            s
        }
        Err(_) => mgr.create_service(&info, access).context("Dienst anlegen")?,
    };
    service.set_description(DESCRIPTION)?;
    let restart = |secs| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(secs) };
    service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart(5), restart(10), restart(60)]),
    })?;
    service.set_failure_actions_on_non_crash_failures(true)?;
    if service.query_status()?.current_state != ServiceState::Running {
        service.start(&[] as &[&OsStr]).context("Dienst starten")?;
    }
    info!("Dienst „{NAME}“ eingerichtet: {}", exe.display());
    Ok(())
}

/// Stoppt und entfernt den Dienst. Kein Fehler, wenn es ihn nicht gibt.
pub fn uninstall() -> Result<()> {
    let mgr = manager(ServiceManagerAccess::CONNECT)?;
    let Ok(service) = mgr.open_service(NAME, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE)
    else {
        return Ok(());
    };
    if service.query_status()?.current_state != ServiceState::Stopped {
        let _ = service.stop();
        let start = Instant::now();
        while service.query_status()?.current_state != ServiceState::Stopped {
            if start.elapsed() > Duration::from_secs(20) {
                bail!("Dienst lässt sich nicht stoppen");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    service.delete().context("Dienst entfernen")?;
    info!("Dienst „{NAME}“ entfernt");
    Ok(())
}

/// Ob der Dienst eingerichtet ist und läuft (auch ohne Adminrechte).
pub fn is_running() -> bool {
    let Ok(mgr) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) else {
        return false;
    };
    mgr.open_service(NAME, ServiceAccess::QUERY_STATUS)
        .and_then(|s| s.query_status())
        .is_ok_and(|s| matches!(s.current_state, ServiceState::Running | ServiceState::StartPending))
}
