use std::process::ExitCode;

const HELP: &str = "mouse-profiles 0.1.0\n\nUsage:\n  mouse-profiles --run             Start the session remapper (second launch replaces it)\n  mouse-profiles --native-smoke    Run isolated injected capture checks, then exit\n  mouse-profiles --physical-batch  Record one user-operated physical capture checklist\n  mouse-profiles --native-info     Inspect own hook module/desktop; no hooks or input\n  mouse-profiles --help            Show this help without installing hooks\n  mouse-profiles --version         Show version\n\nNo startup settings are changed by these commands. Do not run another remapper\nalongside this one. Exit via the tray menu or close the console. Release source\ncontrols before changing applications: started game actions intentionally follow focus.\nSee README.md and DEPLOYMENT.md for startup, tests and rollback.\n";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    };
    #[cfg(windows)]
    if command == "--raw-observer" {
        let owner = args.next().and_then(|s| s.to_str()?.parse::<u32>().ok());
        let window = args.next().and_then(|s| s.to_str()?.parse::<usize>().ok());
        if let (Some(owner), Some(window), None) = (owner, window, args.next()) {
            return finish(mouse_profiles::native::raw_observer(owner, window));
        }
        eprintln!("Invalid internal raw observer invocation.");
        return ExitCode::from(2);
    }
    if args.next().is_some() {
        eprintln!("Expected one command. Use --help.");
        return ExitCode::from(2);
    }
    if command == "--help" || command == "-h" {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if command == "--version" {
        println!("mouse-profiles {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    let result = if command == "--run" {
        mouse_profiles::native::run()
    } else if command == "--native-smoke" {
        mouse_profiles::native::native_smoke()
    } else if command == "--native-info" {
        mouse_profiles::native::native_info()
    } else if command == "--physical-batch" {
        mouse_profiles::native::physical_batch()
    } else {
        eprintln!("Unknown command. Use --help.");
        return ExitCode::from(2);
    };
    #[cfg(not(windows))]
    let result: Result<(), String> = Err("The native remapper requires Windows.".into());
    finish(result)
}

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mouse-profiles: {error}");
            ExitCode::FAILURE
        }
    }
}
