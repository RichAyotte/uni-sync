use std::env;
use std::path::PathBuf;

mod devices;

fn main() -> Result<(), std::io::Error> {
    let mut configs = devices::Configs { configs: vec![] };

    let args: Vec<String> = env::args().collect();

    if args.get(1).is_some_and(|arg| arg == "--status") {
        if let Err(e) = devices::status() {
            eprintln!("uni-sync: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let mut config_path: PathBuf = env::current_exe()?;

    if args.len() == 2 {
        config_path.clear();
        config_path.push(&args[1]);
    } else {
        config_path.pop();
        config_path.push("uni-sync.json");
    }

    #[cfg(target_os = "linux")]
    {
        config_path.clear();
        config_path.push("/etc/uni-sync/uni-sync.json");
    }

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
