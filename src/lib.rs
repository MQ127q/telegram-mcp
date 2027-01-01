mod approval;
mod approval_form;
mod mcp;
mod synthetic;

#[cfg(all(windows, feature = "live"))]
mod live;

use std::ffi::OsString;

use rmcp::{ServerHandler, ServiceExt, transport::stdio};

use crate::{mcp::TelegramTools, synthetic::Synthetic};

#[cfg(all(windows, feature = "live"))]
pub use crate::live::setup;

pub async fn serve_synthetic(args: &[OsString]) -> Result<(), &'static str> {
    serve(TelegramTools::new(Synthetic::from_args(args)?)).await
}

pub async fn serve_approval_demo() -> Result<(), &'static str> {
    serve(approval::ApprovalDemo::default()).await
}

pub async fn serve_telegram(offline: bool) -> Result<(), &'static str> {
    #[cfg(all(windows, feature = "live"))]
    {
        serve(live::SavedMessageTools::production(offline)).await
    }
    #[cfg(not(all(windows, feature = "live")))]
    {
        let _ = offline;
        Err("Telegram requires a Windows build with the live feature.")
    }
}

pub async fn serve_saved_fixture() -> Result<(), &'static str> {
    #[cfg(all(windows, feature = "live"))]
    {
        serve(live::SavedMessageTools::production(false)).await
    }
    #[cfg(not(all(windows, feature = "live")))]
    {
        Err("Saved Messages support requires a Windows build with the live feature.")
    }
}

async fn serve(handler: impl ServerHandler) -> Result<(), &'static str> {
    let server = handler
        .serve(stdio())
        .await
        .map_err(|_| "MCP stdio initialization failed.")?;
    server
        .waiting()
        .await
        .map_err(|_| "MCP stdio task failed.")?;
    Ok(())
}
