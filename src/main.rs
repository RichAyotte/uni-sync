use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

mod devices;

#[derive(Debug, PartialEq)]
enum Command {
    Apply(Option<PathBuf>),
    Status,
    Help,
}

#[derive(Debug, PartialEq)]
enum UsageError {
    UnknownOption(OsString),
    UnusedConfigPath(PathBuf),
    TooManyArguments,
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UsageError::UnknownOption(option) => {
                write!(f, "unknown option {}", option.display())
            }
            UsageError::UnusedConfigPath(path) => write!(
                f,
                "unexpected argument {}: the configuration path is always {LINUX_CONFIG}",
                path.display()
            ),
            UsageError::TooManyArguments => write!(f, "too many arguments"),
        }
    }
}

const LINUX_CONFIG: &str = "/etc/uni-sync/uni-sync.json";

/// `fixed_config` is the one configuration path the platform uses, or `None` where the
/// path is taken from the command line. A path argument equal to it is accepted, since
/// upstream's install.sh writes a unit that passes it.
fn parse_args(
    args: impl IntoIterator<Item = OsString>,
    fixed_config: Option<&Path>,
) -> Result<Command, UsageError> {
    let mut args = args.into_iter();
    let Some(arg) = args.next() else {
        return Ok(Command::Apply(None));
    };
    if args.next().is_some() {
        return Err(UsageError::TooManyArguments);
    }
    if arg == "--status" {
        return Ok(Command::Status);
    }
    if arg == "--help" || arg == "-h" {
        return Ok(Command::Help);
    }
    if arg.as_encoded_bytes().starts_with(b"-") {
        return Err(UsageError::UnknownOption(arg));
    }
    let path = PathBuf::from(arg);
    match fixed_config {
        Some(fixed) if path == fixed => Ok(Command::Apply(None)),
        Some(_) => Err(UsageError::UnusedConfigPath(path)),
        None => Ok(Command::Apply(Some(path))),
    }
}

fn usage() -> String {
    let config = if cfg!(target_os = "linux") {
        format!("as {LINUX_CONFIG} says")
    } else {
        "as config-path, or uni-sync.json beside the program, says".to_string()
    };
    let synopsis = if cfg!(target_os = "linux") {
        "uni-sync [--status | --help]"
    } else {
        "uni-sync [--status | --help | config-path]"
    };
    format!(
        "usage: {synopsis}\n\n\
         With no option, sets the channels of every Lian Li UNI FAN hub\n\
         {config}.\n\n  \
         --status    print each hub's fan speed per channel, changing nothing\n  \
         -h, --help  print this help\n"
    )
}

fn main() -> Result<(), std::io::Error> {
    let mut configs = devices::Configs { configs: vec![] };

    let fixed_config = cfg!(target_os = "linux").then(|| Path::new(LINUX_CONFIG));
    let config_arg = match parse_args(env::args_os().skip(1), fixed_config) {
        Ok(Command::Apply(config_arg)) => config_arg,
        Ok(Command::Status) => {
            if let Err(e) = devices::status() {
                eprintln!("uni-sync: {e}");
                std::process::exit(1);
            }
            return Ok(());
        }
        Ok(Command::Help) => {
            print!("{}", usage());
            return Ok(());
        }
        Err(e) => {
            eprint!("uni-sync: {e}\n\n{}", usage());
            std::process::exit(2);
        }
    };

    let config_path = match (fixed_config, config_arg) {
        (Some(fixed), _) => fixed.to_path_buf(),
        (None, Some(path)) => path,
        (None, None) => {
            let mut beside_program = env::current_exe()?;
            beside_program.pop();
            beside_program.push("uni-sync.json");
            beside_program
        }
    };

    #[cfg(target_os = "linux")]
    {
        let dir = std::path::Path::new("/etc/uni-sync");
        if !dir.exists() {
            if let Err(e) = std::fs::create_dir(dir) {
                eprintln!(
                    "Failed to create directory: {}, error: {}",
                    dir.to_string_lossy(),
                    e
                );
            }
        }
    }

    if config_path.exists() {
        println!("Loading configuration {}", config_path.display());
    } else {
        println!(
            "Config path {} does not exist. Generating default configuration.",
            config_path.display()
        );
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&configs).unwrap(),
        )?;
    }

    let config_content = std::fs::read_to_string(&config_path)?;
    configs = serde_json::from_str::<devices::Configs>(&config_content)?;

    let new_configs = match devices::run(configs) {
        Ok(new_configs) => new_configs,
        Err(e) => {
            eprintln!("uni-sync: {e}");
            std::process::exit(1);
        }
    };
    std::fs::write(&config_path, serde_json::to_string_pretty(&new_configs)?)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ETC_CONFIG: &str = "/etc/uni-sync/uni-sync.json";

    fn parse(args: &[&str], fixed_config: Option<&str>) -> Result<Command, UsageError> {
        parse_args(args.iter().map(OsString::from), fixed_config.map(Path::new))
    }

    #[test]
    fn no_arguments_applies_the_settings() {
        for fixed_config in [Some(ETC_CONFIG), None] {
            assert_eq!(parse(&[], fixed_config), Ok(Command::Apply(None)));
        }
    }

    #[test]
    fn recognises_status_and_help() {
        for fixed_config in [Some(ETC_CONFIG), None] {
            assert_eq!(parse(&["--status"], fixed_config), Ok(Command::Status));
            assert_eq!(parse(&["--help"], fixed_config), Ok(Command::Help));
            assert_eq!(parse(&["-h"], fixed_config), Ok(Command::Help));
        }
    }

    #[test]
    fn refuses_an_unknown_option() {
        for fixed_config in [Some(ETC_CONFIG), None] {
            for option in ["--statsu", "-s", "-"] {
                assert_eq!(
                    parse(&[option], fixed_config),
                    Err(UsageError::UnknownOption(option.into())),
                    "{option} with {fixed_config:?}"
                );
            }
        }
    }

    #[test]
    fn refuses_more_than_one_argument() {
        for fixed_config in [Some(ETC_CONFIG), None] {
            assert_eq!(
                parse(&["--status", "--help"], fixed_config),
                Err(UsageError::TooManyArguments)
            );
        }
    }

    #[test]
    fn accepts_the_fixed_config_path_it_already_uses() {
        assert_eq!(
            parse(&[ETC_CONFIG], Some(ETC_CONFIG)),
            Ok(Command::Apply(None))
        );
    }

    #[test]
    fn refuses_a_config_path_it_would_ignore() {
        for path in ["other.json", "status"] {
            assert_eq!(
                parse(&[path], Some(ETC_CONFIG)),
                Err(UsageError::UnusedConfigPath(path.into())),
                "{path}"
            );
        }
    }

    #[test]
    fn uses_a_config_path_where_none_is_fixed() {
        assert_eq!(
            parse(&["my-uni-sync.json"], None),
            Ok(Command::Apply(Some("my-uni-sync.json".into())))
        );
    }
}
