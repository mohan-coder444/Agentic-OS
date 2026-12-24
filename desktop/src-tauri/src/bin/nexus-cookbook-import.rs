use nexus_desktop::core::cookbook::import;
use std::path::{Path, PathBuf};

fn main() {
    match run(std::env::args().skip(1)) {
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

fn run(
    args: impl IntoIterator<Item = String>,
) -> Result<import::ImportReport, (i32, &'static str)> {
    let mut export = None;
    let mut runtime = None;
    #[cfg(debug_assertions)]
    let mut state = None;
    #[cfg(not(debug_assertions))]
    let state: Option<String> = None;
    let mut floor = 8u64;
    let mut floor_set = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--export-dir" => set_once(&mut export, args.next(), "invalid export directory")?,
            "--runtime-folder" => set_once(&mut runtime, args.next(), "invalid runtime folder")?,
            "--floor-gib" => {
                if floor_set {
                    return Err((2, "duplicate option"));
                }
                let value = args.next().ok_or((2, "invalid floor"))?;
                floor = value.parse().map_err(|_| (2, "invalid floor"))?;
                floor_set = true;
            }
            #[cfg(debug_assertions)]
            "--state-dir" => set_once(&mut state, args.next(), "invalid state directory")?,
            _ => return Err((2, "invalid arguments")),
        }
    }
    if export.is_none() || runtime.is_some() == state.is_some() {
        return Err((2, "select an export directory and one destination option"));
    }
    let export = export.ok_or((2, "missing export directory"))?;
    let (destination, local_app_data) = if let Some(state) = state {
        (Destination::Test(state), None)
    } else {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or((2, "LOCALAPPDATA is unavailable"))?;
        (
            Destination::Project(runtime.ok_or((2, "missing runtime folder"))?),
            Some(local),
        )
    };
    run_import(
        Path::new(&export),
        destination,
        local_app_data.as_deref(),
        floor,
    )
}

fn set_once(
    slot: &mut Option<String>,
    value: Option<String>,
    error: &'static str,
) -> Result<(), (i32, &'static str)> {
    if slot.is_some() {
        return Err((2, "duplicate option"));
    }
    let value = value.filter(|value| !value.is_empty()).ok_or((2, error))?;
    *slot = Some(value);
    Ok(())
}

enum Destination {
    Project(String),
    #[cfg(debug_assertions)]
    Test(String),
}

fn run_import(
    export: &Path,
    destination: Destination,
    local_app_data: Option<&Path>,
    floor: u64,
) -> Result<import::ImportReport, (i32, &'static str)> {
    let (planned, state_path, project_id) = match destination {
        Destination::Project(runtime) => {
            let local = local_app_data.ok_or((2, "LOCALAPPDATA is unavailable"))?;
            let runtime = PathBuf::from(runtime);
            let state = import::plan_for_project(
                export,
                local,
                &runtime,
                import::free_space_for(local),
                floor,
            )
            .map_err(map_error)?;
            let (plan, id) = state;
            let path = plan.state_dir().to_path_buf();
            (plan, path, Some(id))
        }
        #[cfg(debug_assertions)]
        Destination::Test(state) => {
            let path = PathBuf::from(state);
            let anchor = path.parent().ok_or((2, "invalid state directory"))?;
            let plan = import::plan(export, &path, import::free_space_for(anchor), floor)
                .map_err(map_error)?;
            (plan, path, None)
        }
    };
    if let Some(id) = project_id {
        println!(
            "state path: {}; project: {}",
            state_path.display(),
            id.chars().take(4).collect::<String>()
        );
    }
    import::apply(planned).map_err(map_error)
}

fn map_error(error: import::ImportError) -> (i32, &'static str) {
    match error {
        import::ImportError::LowSpace => (4, "free space below floor"),
        import::ImportError::Conflict => (3, "destination conflict"),
        _ => (2, "invalid export or import failed"),
    }
}

#[cfg(all(test, not(debug_assertions)))]
#[test]
fn test_state_directory_flag_is_not_compiled_into_release_parser() {
    assert_eq!(
        run(["--state-dir".to_owned(), "untrusted".to_owned()]).unwrap_err(),
        (2, "invalid arguments")
    );
}
