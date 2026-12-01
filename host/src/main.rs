use anyhow::{Context, Result, bail};
use rill_host::{Host, HostConfig};
use rill_protocol::Role;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("rill-host {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    #[cfg(windows)]
    if let Some(mode) = std::env::args().nth(1) {
        match mode.as_str() {
            "--broker-service" => return rill_host::boot::run_broker(),
            "--transport-service" => return rill_host::boot::run_transport(),
            "--console-helper" => return rill_host::boot::run_console_helper(),
            "--install-services" => return rill_host::boot::install(),
            "--stop-services" => return rill_host::boot::stop_installed(false),
            "--remove-services" => return rill_host::boot::stop_installed(true),
            "--update-now" => {
                rill_host::boot::request_update()?;
                println!("Rill update check requested. The service installs updates when Rill is closed and no viewers are connected.");
                return Ok(());
            }
            _ => {}
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let mut flags = std::env::args().skip(1);
    let mut config = HostConfig::default();
    let mut directory = PathBuf::from(".rill-test");
    let mut synthetic = false;
    let mut tailscale = false;
    let mut cap = None;
    let mut invite = None;
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--synthetic" => synthetic = true,
            "--tailscale" => tailscale = true,
            "--state" => directory = flags.next().context("missing directory")?.into(),
            "--port" => config.port = flags.next().context("missing port")?.parse()?,
            "--cap-kbps" => {
                cap = Some(
                    flags
                        .next()
                        .context("missing rate")?
                        .parse::<u32>()?
                        .clamp(12, 8000)
                        * 1000,
                )
            }
            "--view-invite" => invite = Some(Role::View),
            "--control-invite" => invite = Some(Role::Control),
            _ => bail!("unknown option {flag}"),
        }
    }
    if tailscale {
        config.tailnet = rill_host::find_tailscale().await;
    }
    if synthetic {
        config.label = "Rill test fixture".into();
    }
    let host = Host::start_with_options(&directory, config, synthetic, cap).await?;
    if let Some(role) = invite {
        println!("{}", host.invite(role)?);
    }
    tokio::signal::ctrl_c().await?;
    host.stop();
    Ok(())
}
