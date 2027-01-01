#[cfg(windows)]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    use std::{env, process::ExitCode};

    use telegram_mcp::setup;

    let args: Vec<_> = env::args_os().skip(1).collect();
    if args == ["--help"] {
        println!("{}", setup::USAGE);
        return ExitCode::SUCCESS;
    }
    let result = match args.as_slice() {
        [command] => match command.to_str() {
            Some(command) => setup::run(command).await,
            None => Err(setup::USAGE),
        },
        _ => Err(setup::USAGE),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("Telegram login requires Windows Credential Manager.");
    std::process::ExitCode::FAILURE
}
