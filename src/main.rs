use std::{env, process::ExitCode};

use telegram_mcp::{serve_approval_demo, serve_saved_fixture, serve_synthetic, serve_telegram};

const USAGE: &str = "Usage: telegram-mcp --telegram\n\
                     Run as a local read-only Telegram MCP stdio server (Windows live build).";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args == ["--help"] {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    let result = if args == ["--telegram"] || args == ["--telegram", "--offline"] {
        serve_telegram(args.len() == 2).await
    } else if args == ["--approval-demo"] {
        serve_approval_demo().await
    } else if args == ["--live-saved-message"] {
        serve_saved_fixture().await
    } else {
        serve_synthetic(&args).await
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
