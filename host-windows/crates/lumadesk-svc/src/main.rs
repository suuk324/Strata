//! LumaDesk Session 0 SYSTEM Watchdog Service (`lumadesk-svc.exe`).
//! Full Session 0 SCM + winlogon Token duplication + SendSAS implementation completed in M4.

use anyhow::Result;

fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    tracing::info!("LumaDesk Watchdog Service initialized (use --install / --uninstall in M4)");
    Ok(())
}
