//! Read-only client-export content audit: `cargo run -p ro3-data --bin audit -- DATA_DIR`.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(root) = args.next().map(PathBuf::from) else {
        eprintln!("usage: ro3-audit DATA_DIR");
        return ExitCode::from(2);
    };
    if args.next().is_some() {
        eprintln!("usage: ro3-audit DATA_DIR");
        return ExitCode::from(2);
    }
    let data = std::sync::Arc::new(ro3_data::GameData::load(root));
    let world = ro3_data::WorldData::new(data.clone());
    let report = ro3_data::audit::audit(&data, &world);
    match serde_json::to_string_pretty(&report) {
        Ok(json) => println!("{json}"),
        Err(error) => {
            eprintln!("cannot serialize audit: {error}");
            return ExitCode::from(2);
        }
    }
    if report.ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
