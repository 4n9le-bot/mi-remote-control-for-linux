use remote_input::{button_mapping, config, system};
use std::{env, error::Error, path::PathBuf, process::ExitCode};

const USAGE: &str = "Usage: remote-input [apply-buttons CONFIG_PATH]";

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {
            let config = config::load(&config::default_path()?)?;
            config.aliyun.validate()?;
            system::run(config)
        }
        [command, path] if command == "apply-buttons" => {
            let config = config::load(&PathBuf::from(path))?;
            button_mapping::apply(&config.buttons)
        }
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("remote-input: {error}");
            ExitCode::FAILURE
        }
    }
}
