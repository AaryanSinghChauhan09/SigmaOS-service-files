//! SigmaOS-service-files — systemd unit file manager CLI.
//!
//! Commands:
//!   list [pattern]           list unit files (name + path)
//!   cat <unit>               print unit file
//!   show <unit>              parsed key summary
//!   enabled <unit>           is-enabled state
//!   enable <unit>            create .wants/.requires symlinks
//!   disable <unit>           remove them
//!   mask <unit> / unmask     /dev/null mask
//!   verify <unit>            systemd-analyze verify
//!   reload                  systemctl daemon-reload
//!   units-systemctl          systemctl list-unit-files
//!
//! Env: SIGMAOS_UNIT_DIRS, SIGMAOS_ETC_SYSTEMD, SIGMAOS_SYSTEMCTL,
//! SIGMAOS_SYSTEMD_ANALYZE.

use std::process::ExitCode;

use service_files::{
    daemon_reload, disable, enable, is_enabled, list_unit_files, list_unit_files_systemctl,
    load_unit, mask, unmask, verify,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-service-files: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-service-files <list|cat|show|enabled|enable|disable|mask|unmask|verify|reload|units-systemctl> ...");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "list" => {
            let pat = args.get(1).map(String::as_str).unwrap_or("");
            let files = list_unit_files();
            for (name, path) in files {
                if pat.is_empty() || name.contains(pat) {
                    println!("{name}\t{}", path.display());
                }
            }
            ExitCode::SUCCESS
        }
        "cat" => {
            let Some(u) = args.get(1) else { return usage() };
            match load_unit(u) {
                Ok(uf) => match std::fs::read_to_string(&uf.path) {
                    Ok(t) => {
                        print!("{t}");
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                },
                Err(e) => fail(e),
            }
        }
        "show" => {
            let Some(u) = args.get(1) else { return usage() };
            match load_unit(u) {
                Ok(uf) => {
                    println!("unit: {}", uf.name);
                    println!("path: {}", uf.path.display());
                    for sec in uf.section_names() {
                        println!("[{sec}]");
                        for (k, vals) in uf.sections.get(sec).unwrap() {
                            for v in vals {
                                println!("{k}={v}");
                            }
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "enabled" => {
            let Some(u) = args.get(1) else { return usage() };
            let s = is_enabled(u);
            println!("{s}");
            if s == "masked" || s == "not-found" {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        "enable" => {
            let Some(u) = args.get(1) else { return usage() };
            match enable(u) {
                Ok(links) => {
                    for l in links {
                        println!("created {l}");
                    }
                    println!("{u} enabled");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "disable" => {
            let Some(u) = args.get(1) else { return usage() };
            match disable(u) {
                Ok(links) => {
                    for l in links {
                        println!("removed {l}");
                    }
                    println!("{u} disabled");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "mask" => {
            let Some(u) = args.get(1) else { return usage() };
            match mask(u) {
                Ok(p) => {
                    println!("masked {u} -> {}", p.display());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "unmask" => {
            let Some(u) = args.get(1) else { return usage() };
            match unmask(u) {
                Ok(true) => {
                    println!("unmasked {u}");
                    ExitCode::SUCCESS
                }
                Ok(false) => {
                    println!("{u} was not masked");
                    ExitCode::from(1)
                }
                Err(e) => fail(e),
            }
        }
        "verify" => {
            let Some(u) = args.get(1) else { return usage() };
            match verify(u) {
                Ok(problems) => {
                    if problems.is_empty() {
                        println!("{u}: OK");
                        ExitCode::SUCCESS
                    } else {
                        for p in problems {
                            println!("{p}");
                        }
                        ExitCode::from(1)
                    }
                }
                Err(e) => fail(e),
            }
        }
        "reload" => match daemon_reload() {
            Ok(()) => {
                println!("daemon reloaded");
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "units-systemctl" => match list_unit_files_systemctl() {
            Ok(v) => {
                for (name, state, preset) in v {
                    println!("{name}\t{state}\t{preset}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        _ => usage(),
    }
}
