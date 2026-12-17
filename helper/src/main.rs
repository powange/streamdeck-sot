//! sot-server: finds the Sea of Thieves server you are connected to and writes it to
//! %LOCALAPPDATA%\sot-server\status.json for the streamdeck-sot Stream Deck plugin.
//!
//!   sot-server.exe                 (double-click) install, or uninstall / diagnose when already installed
//!   sot-server.exe --install       install: copy to %LOCALAPPDATA%\Programs\sot-server, start at each logon (one UAC)
//!   sot-server.exe --uninstall     remove the scheduled task and the installed copy
//!   sot-server.exe --diagnose      capture 30 s (in game) and open a report
//!   sot-server.exe --run           detection loop (what the scheduled task runs; needs administrator rights)
//!
//! It never reads or touches the game: it only counts the UDP packets the game exchanges with its servers.

// Off Windows only the detection core is built, for its tests.
#![cfg_attr(not(windows), allow(dead_code))]
// A GUI-subsystem program: the scheduled task must not open a console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod detection;
mod flows;
mod regions;
mod status;
#[cfg(windows)]
mod task;
#[cfg(windows)]
mod win;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Appends a line to sot-server.log in the status folder (and to the console, when there is one).
pub fn log(message: &str) {
    let line = format!("{} {message}", status::iso8601(std::time::SystemTime::now()));
    println!("{line}");
    if let Some(path) = LOG_PATH.get() {
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// Starts the log in `dir`, keeping the previous one as sot-server.old.log once it passes 1 MB.
fn init_log(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("sot-server.log");
    if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("sot-server.old.log"));
    }
    let _ = LOG_PATH.set(path);
}

fn default_status_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    base.join("sot-server")
}

/// Value following `name` on the command line.
fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("sot-server only runs on Windows (the detection core is tested on every platform with `cargo test`).");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    win::attach_parent_console();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let status_dir = arg_value(&args, "--status-dir").map(PathBuf::from).unwrap_or_else(default_status_dir);
    init_log(&status_dir);
    let command = args.first().map(String::as_str).unwrap_or("");

    let code = match command {
        "--run" => {
            run(&status_dir);
            0
        }
        "--install" => install(&status_dir, false),
        "--uninstall" => uninstall(&status_dir, false),
        "--diagnose" => diagnose(&status_dir, false),
        "--install-elevated" => {
            let user = arg_value(&args, "--user").unwrap_or_else(current_user);
            report_elevated("install", task::install_elevated(&status_dir, &user))
        }
        "--uninstall-elevated" => report_elevated("uninstall", task::uninstall_elevated(&status_dir)),
        "--diagnose-elevated" => {
            write_diagnostic(&status_dir);
            0
        }
        "" => double_click(&status_dir),
        other => {
            println!("Unknown option {other}. Options: --install, --uninstall, --diagnose, --run");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(windows)]
fn current_user() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{user}"),
        _ => user,
    }
}

#[cfg(windows)]
fn report_elevated(what: &str, result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => {
            log(&format!("{what}: done"));
            0
        }
        Err(error) => {
            log(&format!("{what} failed: {error}"));
            1
        }
    }
}

/// Runs `elevated_command` with administrator rights (directly when already elevated). The status folder and the user
/// are passed along: an elevation with another administrator account must still serve THIS player's plugin.
#[cfg(windows)]
fn elevate(status_dir: &Path, elevated_command: &str) -> Option<u32> {
    let args = format!(
        "{elevated_command} --status-dir \"{}\" --user \"{}\"",
        status_dir.display(),
        current_user()
    );
    if win::is_elevated() {
        let exe = std::env::current_exe().ok()?;
        let status = std::process::Command::new(exe)
            .args([elevated_command, "--status-dir", &status_dir.to_string_lossy(), "--user", &current_user()])
            .status()
            .ok()?;
        return status.code().map(|c| c as u32);
    }
    win::run_elevated(&args)
}

#[cfg(windows)]
fn install(status_dir: &Path, dialogs: bool) -> i32 {
    let (ok, message) = match elevate(status_dir, "--install-elevated") {
        Some(0) => (
            true,
            format!(
                "sot-server est installé dans {} et démarre automatiquement à chaque ouverture de session.\n\nTu peux supprimer le fichier téléchargé.",
                task::installed_exe(status_dir).display()
            ),
        ),
        Some(_) => (false, format!("L'installation a échoué. Détails dans {}", status_dir.join("sot-server.log").display())),
        None => (false, "Installation annulée (autorisation administrateur refusée).".to_string()),
    };
    finish(ok, &message, dialogs)
}

#[cfg(windows)]
fn uninstall(status_dir: &Path, dialogs: bool) -> i32 {
    let (ok, message) = match elevate(status_dir, "--uninstall-elevated") {
        Some(0) => (true, "sot-server est désinstallé.".to_string()),
        Some(_) => (false, format!("La désinstallation a échoué. Détails dans {}", status_dir.join("sot-server.log").display())),
        None => (false, "Désinstallation annulée (autorisation administrateur refusée).".to_string()),
    };
    finish(ok, &message, dialogs)
}

#[cfg(windows)]
fn diagnose(status_dir: &Path, dialogs: bool) -> i32 {
    match elevate(status_dir, "--diagnose-elevated") {
        Some(_) => {
            let report = status_dir.join("diagnostic.txt");
            let _ = std::process::Command::new("notepad.exe").arg(&report).spawn();
            println!("Report: {}", report.display());
            0
        }
        None => finish(false, "Diagnostic annulé (autorisation administrateur refusée).", dialogs),
    }
}

#[cfg(windows)]
fn finish(ok: bool, message: &str, dialogs: bool) -> i32 {
    println!("{message}");
    if dialogs {
        let icon = if ok { win::MB_ICONINFORMATION } else { win::MB_ICONERROR };
        win::message_box(message, win::MB_OK | icon);
    }
    if ok {
        0
    } else {
        1
    }
}

/// Started without options (double-click): offer what makes sense.
#[cfg(windows)]
fn double_click(status_dir: &Path) -> i32 {
    let is_installed_copy = std::env::current_exe().ok().as_deref() == Some(task::installed_exe(status_dir).as_path());
    if task::is_installed() && !is_installed_copy {
        // A newly downloaded version, started while another one is installed.
        let answer = win::message_box(
            &format!(
                "sot-server est déjà installé.\n\nRemplacer la version installée par celle-ci ({}) ?",
                env!("CARGO_PKG_VERSION")
            ),
            win::MB_YESNO | win::MB_ICONQUESTION,
        );
        return if answer == win::IDYES { install(status_dir, true) } else { 0 };
    }
    if task::is_installed() {
        let answer = win::message_box(
            "sot-server est installé : il démarre à l'ouverture de session et indique au plugin Stream Deck le serveur Sea of Thieves sur lequel tu joues.\n\n\
             Oui : diagnostic de 30 s (à lancer en jeu, sur un serveur)\n\
             Non : désinstaller\n\
             Annuler : ne rien faire",
            win::MB_YESNOCANCEL | win::MB_ICONQUESTION,
        );
        match answer {
            win::IDYES => diagnose(status_dir, true),
            win::IDNO => uninstall(status_dir, true),
            _ => 0,
        }
    } else {
        let answer = win::message_box(
            "Installer sot-server ?\n\n\
             Il démarre à chaque ouverture de session et indique au plugin Stream Deck le serveur Sea of Thieves sur lequel tu joues. \
             Il observe le trafic réseau du jeu, ce que Windows réserve aux administrateurs : une autorisation est demandée une seule fois, maintenant.\n\n\
             Il ne lit ni ne modifie le jeu.",
            win::MB_YESNO | win::MB_ICONQUESTION,
        );
        if answer == win::IDYES {
            install(status_dir, true)
        } else {
            0
        }
    }
}

/// The detection loop: one capture window after another, the verdict written to status.json.
#[cfg(windows)]
fn run(status_dir: &Path) {
    use detection::{DetectionState, GameEvent, SocketlessOutcome, WindowOutcome};
    use status::{Game, Published};
    use std::time::{Duration, Instant, SystemTime};

    let Some(_instance) = win::single_instance("Local\\sot-server") else {
        log("another sot-server is already running");
        return;
    };
    let regions = regions::Regions::embedded();
    log(&format!(
        "started (version {}, {} Azure prefixes, elevated: {})",
        env!("CARGO_PKG_VERSION"),
        regions.len(),
        win::is_elevated()
    ));
    let region_of = |ip: &str| regions.lookup(ip).map(str::to_string);

    let mut state = DetectionState::new();
    let mut published = Published::new();
    let mut last_logged: (Game, Option<(String, u16)>) = (Game::Closed, None);

    loop {
        let pids = win::find_game_pids();
        let pause = if pids.is_empty() {
            state.on_game_closed();
            published.closed();
            Duration::from_secs(3)
        } else {
            let ports = win::udp_ports_of(&pids);
            if ports.is_empty() {
                match state.on_socketless(Instant::now()) {
                    SocketlessOutcome::Launching => published.launching(),
                    SocketlessOutcome::FellBack => published.menu(),
                    SocketlessOutcome::Holding | SocketlessOutcome::Away => {}
                }
                Duration::from_secs(2)
            } else {
                let capture = win::capture(&ports, Duration::from_secs(2));
                published.error = (capture.opened == 0).then_some("capture-denied");
                match state.on_window(&capture.flows, Instant::now()) {
                    WindowOutcome::InGame { host_ip, session, event } => {
                        match &event {
                            GameEvent::NewGame { local_port } => log(&format!("new game connection to {host_ip} (local port {local_port})")),
                            GameEvent::HostMigrated { from } => log(&format!("host migrated {from} -> {host_ip}, same game")),
                            GameEvent::SocketMoved { from, to } => {
                                log(&format!("host {host_ip} moved from local port {from} to {to}, same game"))
                            }
                            GameEvent::Resumed => log("host traffic is back: the exit was false"),
                            GameEvent::Entered | GameEvent::Steady => {}
                        }
                        published.in_game(host_ip, session, SystemTime::now(), region_of);
                    }
                    WindowOutcome::Holding { session } => published.holding(session, SystemTime::now(), region_of),
                    WindowOutcome::FellBack | WindowOutcome::Menu => published.menu(),
                    WindowOutcome::HostPending { host_ip, local_port } => {
                        log(&format!("host-class traffic on another socket ({local_port}) to {host_ip}: waiting one more window"))
                    }
                }
                if published.game == Game::InGame {
                    Duration::from_millis(1000)
                } else {
                    Duration::from_millis(400)
                }
            }
        };

        let current = (published.game, published.server.clone());
        if current != last_logged {
            match &current {
                (Game::InGame, Some((ip, port))) => log(&format!(
                    "server {ip}:{port} (host {}, region {})",
                    published.host.as_deref().unwrap_or("?"),
                    published.region.as_deref().unwrap_or("?")
                )),
                (game, _) => log(&format!("game: {game:?}")),
            }
            last_logged = current;
        }
        if let Err(error) = status::write_status(status_dir, &published.to_json(SystemTime::now())) {
            log(&format!("cannot write the status file: {error}"));
        }
        std::thread::sleep(pause);
    }
}

/// 30 s of capture, window by window, written to diagnostic.txt: what the detection sees, to check it in game.
#[cfg(windows)]
fn write_diagnostic(status_dir: &Path) {
    use std::fmt::Write as _;
    use std::time::{Duration, Instant};

    let mut report = String::new();
    let _ = writeln!(report, "sot-server {} diagnostic, {}", env!("CARGO_PKG_VERSION"), status::iso8601(std::time::SystemTime::now()));
    let _ = writeln!(report, "elevated: {}", win::is_elevated());
    let _ = writeln!(report, "local IPv4: {:?}", win::local_ipv4s());
    let pids = win::find_game_pids();
    let _ = writeln!(report, "SoTGame.exe PIDs: {pids:?}");
    let ports = win::udp_ports_of(&pids);
    let _ = writeln!(report, "game UDP ports: {ports:?}\n");
    let regions = regions::Regions::embedded();

    if ports.is_empty() {
        let _ = writeln!(report, "No game UDP port: start Sea of Thieves and join a server, then run the diagnostic again.");
    } else {
        let mut state = detection::DetectionState::new();
        let start = Instant::now();
        let mut window = 0;
        while start.elapsed() < Duration::from_secs(30) {
            window += 1;
            let capture = win::capture(&ports, Duration::from_secs(2));
            let outcome = state.on_window(&capture.flows, Instant::now());
            let _ = writeln!(
                report,
                "window {window}: {} sockets, {} raw packets, outcome {outcome:?}",
                capture.opened, capture.raw_packets
            );
            for flow in capture.flows.iter().filter(|f| f.plausible).take(12) {
                let _ = writeln!(
                    report,
                    "    :{} <-> {}:{}  {} pkts ({} in / {} out)",
                    flow.local_port, flow.remote_ip, flow.remote_port, flow.packets, flow.inbound, flow.outbound
                );
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let _ = writeln!(report, "\nAccumulated flows:");
        for flow in state.accumulated().iter().filter(|f| f.plausible).take(20) {
            let _ = writeln!(
                report,
                "    :{} <-> {}:{}  {} pkts ({} in / {} out) in {} windows, region {}",
                flow.local_port,
                flow.remote_ip,
                flow.remote_port,
                flow.packets,
                flow.inbound,
                flow.outbound,
                flow.windows,
                regions.lookup(&flow.remote_ip).unwrap_or("?")
            );
        }
    }
    let _ = std::fs::create_dir_all(status_dir);
    let _ = std::fs::write(status_dir.join("diagnostic.txt"), report);
}
