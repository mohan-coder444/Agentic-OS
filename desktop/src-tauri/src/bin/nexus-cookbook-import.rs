use nexus_desktop::core::cookbook::import;
use std::path::PathBuf;

fn main() {
    let result = run();
    match result {
        Ok(report) => println!(
            "import complete; already_imported={}; jobs={}; registry_entries={}",
            report.already_imported, report.jobs, report.registry_entries
        ),
        Err((code, message)) => {
            eprintln!("{message}");
            std::process::exit(code);
        }
    }
}

fn run() -> Result<import::ImportReport, (i32, &'static str)> {
    let mut export = None;
    let mut runtime = None;
    let mut state = None;
    let mut floor = 8u64;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--export-dir" => export = args.next().map(PathBuf::from),
            "--runtime-folder" => runtime = args.next().map(PathBuf::from),
            "--state-dir" => state = args.next().map(PathBuf::from),
            "--floor-gib" => {
                floor = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or((2, "invalid floor"))?
            }
            _ => return Err((2, "invalid arguments")),
        }
    }
    if runtime.is_some() == state.is_some() {
        return Err((2, "select one destination option"));
    }
    let export = export.ok_or((2, "missing export directory"))?;
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", "(Get-PSDrive -Name C).Free"])
        .output()
        .map_err(|_| (2, "cannot measure free space"))?;
    let free = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|_| (2, "cannot measure free space"))?;
    let planned = if let Some(state) = state {
        import::plan(&export, &state, free, floor)
    } else {
        let local = std::env::var_os("LOCALAPPDATA").ok_or((2, "LOCALAPPDATA is unavailable"))?;
        let (planned, id) = import::plan_for_project(
            &export,
            &PathBuf::from(local),
            runtime.as_ref().unwrap(),
            free,
            floor,
        )
        .map_err(|e| match e {
            import::ImportError::LowSpace => (4, "free space below floor"),
            import::ImportError::Conflict => (3, "destination conflict"),
            _ => (2, "invalid export"),
        })?;
        println!(
            "state path: {}; project: {}",
            planned.state_dir().display(),
            id.chars().take(4).collect::<String>()
        );
        Ok(planned)
    }
    .map_err(|e| match e {
        import::ImportError::LowSpace => (4, "free space below floor"),
        import::ImportError::Conflict => (3, "destination conflict"),
        _ => (2, "invalid export"),
    })?;
    import::apply(planned).map_err(|e| match e {
        import::ImportError::LowSpace => (4, "free space below floor"),
        import::ImportError::Conflict => (3, "destination conflict"),
        _ => (2, "import failed"),
    })
}
