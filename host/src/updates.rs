use crate::boot::{Management, manage, report_update};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_SHARE_READ, System::Threading::CREATE_NO_WINDOW,
};

const RELEASES: &str = "https://github.com/ecoded99/rill/releases";
const INSTALLER: &str = "Rill-Windows-x64-Setup.exe";
const STAGED: &str = ".rill-update.exe";
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY: Duration = Duration::from_secs(15 * 60);
const REQUEST_INTERVAL: Duration = Duration::from_secs(10);
const APP_EXIT_GRACE: Duration = Duration::from_secs(5);

enum CheckOutcome {
    Current,
    Busy,
    Started,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    platforms: HashMap<String, Asset>,
}

#[derive(Deserialize)]
struct Asset {
    url: String,
    signature: String,
}

impl Manifest {
    fn newer_asset(&self, installed: &Version) -> Result<Option<&Asset>> {
        let version = Version::parse(&self.version)?;
        ensure!(
            version.pre.is_empty() && version.build.is_empty(),
            "update is not a stable release"
        );
        if version <= *installed {
            return Ok(None);
        }
        let asset = self
            .platforms
            .get("windows-x86_64")
            .context("missing Windows installer")?;
        ensure!(
            asset.url == format!("{RELEASES}/download/v{version}/{INSTALLER}"),
            "unexpected Windows installer URL"
        );
        Ok(Some(asset))
    }
}

fn signature_matches_version(signature: &Signature, version: &str) -> bool {
    signature
        .trusted_comment()
        .split('\t')
        .find_map(|item| item.strip_prefix("version:"))
        == Some(version)
}

pub(crate) fn start(stop: Arc<AtomicBool>, mut requests: mpsc::Receiver<()>) {
    thread::spawn(move || {
        let result = (|| -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                let mut delay = Duration::from_secs(60);
                let mut next_request = Instant::now();
                while !stop.load(Ordering::Acquire) {
                    let Some(requested) = wait_for_check(&mut requests, delay, next_request).await else {
                        break;
                    };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if requested {
                        report_update("checking GitHub Releases on request", false);
                    }
                    let mut request_interval = REQUEST_INTERVAL;
                    delay = match check(&stop, requested).await {
                        Ok(CheckOutcome::Current) => INTERVAL,
                        Ok(CheckOutcome::Busy) => {
                            if requested {
                                report_update("waiting for Rill to be idle before updating", false);
                            }
                            RETRY
                        }
                        Ok(CheckOutcome::Started) => {
                            request_interval = RETRY;
                            RETRY
                        }
                        Err(error) => {
                            report_update(&format!("{error:#}"), true);
                            RETRY
                        }
                    };
                    next_request = Instant::now() + request_interval;
                }
            });
            Ok(())
        })();
        if let Err(error) = result {
            report_update(&format!("{error:#}"), true);
        }
    });
}

async fn wait_for_check(
    requests: &mut mpsc::Receiver<()>,
    delay: Duration,
    next_request: Instant,
) -> Option<bool> {
    tokio::select! {
        () = tokio::time::sleep(delay) => Some(false),
        request = requests.recv() => {
            request?;
            tokio::time::sleep_until(next_request).await;
            Some(true)
        }
    }
}

async fn download(client: &reqwest::Client, url: &str, maximum: usize) -> Result<Vec<u8>> {
    let mut response = client.get(url).send().await?.error_for_status()?;
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= maximum as u64),
        "update response is too large"
    );
    let mut result = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= maximum - result.len(),
            "update response is too large"
        );
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

async fn check(stop: &AtomicBool, requested: bool) -> Result<CheckOutcome> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let directory = executable
        .parent()
        .context("missing Rill installation directory")?;
    let staged = directory.join(STAGED);
    if let Err(error) = fs::remove_file(&staged) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error).context("remove previous update installer");
        }
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 5
                && attempt.url().scheme() == "https"
                && matches!(
                    attempt.url().host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.follow()
            } else {
                attempt.error("unexpected GitHub release redirect")
            }
        }))
        .timeout(Duration::from_secs(180))
        .build()?;
    let metadata = download(
        &client,
        &format!("{RELEASES}/latest/download/latest-public.json"),
        64 * 1024,
    )
    .await
    .context("check GitHub Releases")?;
    let manifest: Manifest =
        serde_json::from_slice(&metadata).context("read the update manifest")?;
    let installed = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let Some(asset) = manifest.newer_asset(&installed)? else {
        report_update(&format!("Windows host {installed} is current"), false);
        return Ok(CheckOutcome::Current);
    };
    let exit_grace = if requested { APP_EXIT_GRACE } else { Duration::ZERO };
    if !idle(directory, exit_grace).await || stop.load(Ordering::Acquire) {
        return Ok(CheckOutcome::Busy);
    }

    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../desktop/src-tauri/tauri.conf.json"))?;
    let key = config["plugins"]["updater"]["pubkey"]
        .as_str()
        .context("missing installed update key")?;
    let public_key = PublicKey::decode(&String::from_utf8(STANDARD.decode(key)?)?)?;
    let signature = Signature::decode(&String::from_utf8(STANDARD.decode(&asset.signature)?)?)?;
    ensure!(
        signature_matches_version(&signature, &manifest.version),
        "signature version does not match the manifest"
    );
    let bytes = download(&client, &asset.url, 96 * 1024 * 1024)
        .await
        .context("download the Windows installer")?;
    public_key
        .verify(&bytes, &signature, false)
        .context("verify the Windows installer signature")?;
    if !idle(directory, Duration::ZERO).await || stop.load(Ordering::Acquire) {
        return Ok(CheckOutcome::Busy);
    }

    launch(directory, &staged, &bytes).context("start the signed Windows installer")?;
    report_update(
        &format!("started background install for {}", manifest.version),
        false,
    );
    Ok(CheckOutcome::Started)
}

async fn idle(directory: &Path, app_exit_grace: Duration) -> bool {
    // Restart Manager cannot close the desktop application across Windows sessions.
    let desktop = directory.join("rill-desktop.exe");
    let deadline = Instant::now() + app_exit_grace;
    while OpenOptions::new().write(true).share_mode(0).open(&desktop).is_err() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    matches!(manage(Management::Status).await, Ok(Some(status))
        if status.is_null() || status.get("viewers").and_then(serde_json::Value::as_u64) == Some(0))
}

#[tokio::test]
async fn explicit_request_wakes_the_scheduled_update_worker() {
    let (request, mut requests) = mpsc::channel(1);
    request.try_send(()).unwrap();
    let woke = tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_check(&mut requests, INTERVAL, Instant::now()),
    )
    .await
    .unwrap();
    assert_eq!(woke, Some(true));
    assert_eq!(
        wait_for_check(&mut requests, Duration::ZERO, Instant::now()).await,
        Some(false)
    );
}

fn launch(directory: &Path, staged: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(staged)?;
    file.write_all(bytes)?;
    drop(file);
    // Hold an open handle that denies writes and replacement through process creation.
    let mut locked = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(staged)?;
    let mut buffer = [0u8; 8192];
    for chunk in bytes.chunks(buffer.len()) {
        locked.read_exact(&mut buffer[..chunk.len()])?;
        ensure!(
            chunk == &buffer[..chunk.len()],
            "staged installer changed after verification"
        );
    }
    ensure!(
        locked.read(&mut buffer[..1])? == 0,
        "staged installer changed size"
    );
    Command::new(staged)
        .current_dir(directory)
        .args(["/S", "/UPDATE", "/RILLBACKGROUND"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[test]
fn automatic_updates_require_a_new_stable_version_and_the_exact_release_asset() {
    let installed = Version::new(0, 2, 8);
    let mut manifest = Manifest {
        version: "0.2.9".into(),
        platforms: HashMap::from([(
            "windows-x86_64".into(),
            Asset {
                url: format!("{RELEASES}/download/v0.2.9/{INSTALLER}"),
                signature: String::new(),
            },
        )]),
    };
    assert!(manifest.newer_asset(&installed).unwrap().is_some());
    manifest.platforms.get_mut("windows-x86_64").unwrap().url =
        format!("{RELEASES}/download/v0.2.7/{INSTALLER}");
    assert!(manifest.newer_asset(&installed).is_err());
    manifest.version = "0.2.8".into();
    assert!(manifest.newer_asset(&installed).unwrap().is_none());
    manifest.version = "0.2.9-rc.1".into();
    assert!(manifest.newer_asset(&installed).is_err());
}
