//! Pull signed releases from an operator-controlled share. No shell commands, executable
//! paths or signing keys are accepted from the Kernel.
use anyhow::{bail, ensure, Context, Result};
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::{Child, Command};
use uuid::Uuid;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_BINARY: u64 = 256 * 1024 * 1024;

#[derive(clap::Args)]
pub struct Options {
    #[arg(long, default_value = "aimp-worker.toml")]
    config: PathBuf,
    /// Control-plane HTTP(S) URL, using its Web port even for split WS deployments.
    #[arg(long)]
    control_url: Option<reqwest::Url>,
    #[arg(long)]
    repository: PathBuf,
    /// Trusted local public key; do not store it on the release share.
    #[arg(long)]
    public: PathBuf,
    #[arg(long, default_value = ".aimp-managed")]
    state_dir: PathBuf,
    #[arg(long)]
    name: Option<String>,
    /// Verify and install a version, without launching a worker or contacting the Kernel.
    #[arg(long)]
    install_only: Option<String>,
}

fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}
fn binary(platform: &str) -> &'static str {
    if platform.starts_with("windows-") {
        "aimp.exe"
    } else {
        "aimp"
    }
}
fn release(v: &str) -> Result<Version> {
    ensure!(v.len() <= 48, "version too long");
    let version = Version::parse(v)?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "only stable releases can be installed"
    );
    Ok(version)
}
fn signed_data(platform: &str, version: &str, bytes: &[u8]) -> String {
    format!(
        "aimp-worker-v1\n{platform}\n{version}\n{:x}\n",
        Sha256::digest(bytes)
    )
}
fn write_new(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(if executable {
                0o700
            } else {
                0o600
            }))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}
pub fn keygen(private: &Path, public: &Path) -> Result<()> {
    ensure!(
        private != public && !public.try_exists()?,
        "choose distinct, unused key paths"
    );
    let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("key generation failed"))?;
    let pair =
        Ed25519KeyPair::from_pkcs8(doc.as_ref()).map_err(|_| anyhow::anyhow!("bad signing key"))?;
    write_new(private, doc.as_ref(), false)?;
    write_new(public, pair.public_key().as_ref(), false)?;
    println!(
        "Worker public key SHA-256 {:x}",
        Sha256::digest(pair.public_key().as_ref())
    );
    Ok(())
}
fn read_limited(path: &Path, max: u64) -> Result<Vec<u8>> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        meta.is_file() && meta.len() > 0 && meta.len() <= max,
        "invalid release file"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "file changed while reading"
    );
    Ok(bytes)
}
#[derive(clap::Args)]
pub struct Publish {
    #[arg(long)]
    repository: PathBuf,
    #[arg(long)]
    private: PathBuf,
    /// Optional cross-built binary. Supply --platform and --release-version together.
    #[arg(long,requires_all=["platform","release_version"])]
    binary: Option<PathBuf>,
    #[arg(long, requires = "binary")]
    platform: Option<String>,
    #[arg(long, requires = "binary")]
    release_version: Option<String>,
}
pub fn publish(opts: Publish) -> Result<()> {
    let platform = opts.platform.unwrap_or_else(platform);
    ensure!(
        matches!(
            platform.as_str(),
            "windows-x86_64"
                | "windows-aarch64"
                | "macos-aarch64"
                | "macos-x86_64"
                | "linux-x86_64"
                | "linux-aarch64"
        ),
        "unsupported platform"
    );
    let version = opts.release_version.as_deref().unwrap_or(VERSION);
    release(version)?;
    let pair = Ed25519KeyPair::from_pkcs8(&read_limited(&opts.private, 4096)?)
        .map_err(|_| anyhow::anyhow!("invalid release signing key"))?;
    let bytes = read_limited(&opts.binary.unwrap_or(std::env::current_exe()?), MAX_BINARY)?;
    let sig = pair.sign(signed_data(&platform, version, &bytes).as_bytes());
    let dir = opts.repository.join(&platform).join(version);
    install_pair(&dir, &platform, &bytes, sig.as_ref())?;
    println!("Published {} {:x}", dir.display(), Sha256::digest(&bytes));
    Ok(())
}
fn install_pair(dir: &Path, platform: &str, data: &[u8], signature: &[u8]) -> Result<()> {
    let parent = dir.parent().context("invalid release path")?;
    fs::create_dir_all(parent)?;
    ensure!(!dir.try_exists()?, "version already installed");
    let stage = tempfile::tempdir_in(parent)?;
    write_new(&stage.path().join(binary(platform)), data, true)?;
    write_new(&stage.path().join("worker.sig"), signature, false)?;
    fs::rename(stage.path(), dir)?;
    Ok(())
}
fn checked(dir: &Path, platform: &str, version: &str, public: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "not a release directory"
    );
    let data = read_limited(&dir.join(binary(platform)), MAX_BINARY)?;
    let sig = read_limited(&dir.join("worker.sig"), 64)?;
    let message = signed_data(platform, version, &data);
    signature::UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(message.as_bytes(), &sig)
        .map_err(|_| anyhow::anyhow!("invalid worker signature, version or platform"))?;
    Ok((data, sig))
}
fn install(opts: &Options, v: &str, public: &[u8]) -> Result<PathBuf> {
    release(v)?;
    let platform = platform();
    let dir = opts.state_dir.join("versions").join(v);
    if !dir.try_exists()? {
        let source = opts.repository.join(&platform).join(v);
        let (bytes, sig) = checked(&source, &platform, v, public)?;
        install_pair(&dir, &platform, &bytes, &sig)?;
    }
    checked(&dir, &platform, v, public)?;
    Ok(dir.join(binary(&platform)))
}
async fn preflight(path: &Path, expected: &str) -> Result<()> {
    let mut cmd = Command::new(path);
    cmd.arg("--version").kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await??;
    let reported = std::str::from_utf8(&output.stdout)?
        .split_whitespace()
        .last();
    ensure!(
        output.status.success() && reported == Some(expected),
        "installed binary version differs from signed release"
    );
    Ok(())
}

fn launch(opts: &Options, path: &Path, id: Uuid) -> Result<Child> {
    let mut cmd = Command::new(path);
    cmd.arg("node")
        .arg("join")
        .arg("--config")
        .arg(&opts.config)
        .arg("--managed-id")
        .arg(id.to_string())
        .kill_on_drop(true);
    if let Some(n) = &opts.name {
        cmd.arg("--name").arg(n);
    }
    Ok(cmd.spawn()?)
}
#[derive(Deserialize)]
struct Decision {
    target: Option<String>,
    registered: bool,
    restart: bool,
    current: Option<String>,
}
async fn poll(
    client: &reqwest::Client,
    url: &reqwest::Url,
    token: &str,
    id: Uuid,
    ready: Option<&str>,
) -> Result<Decision> {
    Ok(client
        .post(url.clone())
        .bearer_auth(token)
        .json(&serde_json::json!({"id":id,"ready":ready}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}
fn remember(path: &Path, v: &str) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(v.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
pub async fn run(opts: Options) -> Result<()> {
    fs::create_dir_all(&opts.state_dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(opts.state_dir.join("launcher.lock"))?;
    lock.try_lock()
        .context("another launcher owns this state directory")?;
    let public = read_limited(&opts.public, 32)?;
    ensure!(public.len() == 32, "expected a 32 byte Ed25519 public key");
    if let Some(v) = &opts.install_only {
        let path = install(&opts, v, &public)?;
        preflight(&path, v).await?;
        println!("Verified and installed {}", path.display());
        return Ok(());
    }
    let mut url = opts.control_url.clone().context("missing --control-url")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "use an HTTP(S) control-plane origin"
    );
    url.set_path("/api/v1/worker/update");
    let token = std::env::var("AIMP_NODE_TOKEN").context("set a per-node AIMP_NODE_TOKEN")?;
    ensure!(!token.trim().is_empty(), "empty node token");
    aimp_model::AimpConfig::load_file(&opts.config)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()?;
    let pointer = opts.state_dir.join("current");
    let mut id = Uuid::new_v4();
    let mut current = if pointer.try_exists()? {
        fs::read_to_string(&pointer)?
    } else {
        poll(&client, &url, &token, id, None)
            .await
            .context("first install requires a bound worker token and reachable Web endpoint")?
            .target
            .unwrap_or_else(|| VERSION.into())
    };
    let path = install(&opts, &current, &public)?;
    preflight(&path, &current).await?;
    let mut child = launch(&opts, &path, id)?;
    let mut rejected = None;
    let mut fallback: Option<String> = None;
    let mut confirmed = false;
    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            status=child.wait()=>{
                let Some(old)=fallback.take() else{bail!("worker exited: {}",status?);};
                eprintln!("Worker {current} exited before registration, reverting to {old}");
                rejected=Some(current);
                current=old;
                id=Uuid::new_v4();
                child=launch(&opts,&install(&opts,&current,&public)?,id)?;
                confirmed=false;
            }
            _=tokio::signal::ctrl_c()=>{child.kill().await?;return Ok(());}
            _=ticker.tick()=>{
                let d=match poll(&client,&url,&token,id,None).await{
                    Ok(d)=>d,Err(e)=>{eprintln!("Update polling failed: {e}");continue;}
                };
                if !d.registered {continue;}
                if d.current.as_deref()!=Some(current.as_str()){eprintln!("Package metadata differs from running Worker version");continue;}
                if !confirmed{
                    if let Err(e)=remember(&pointer,&current) {
                        eprintln!("Worker active but cannot persist version pointer: {e}");
                        continue;
                    }
                    confirmed=true;
                    fallback=None;
                    println!("Worker {current} registered");
                }
                let Some(next)=d.target else{continue;};
                if rejected.as_ref()==Some(&next) || !release(&next).is_ok_and(|v|v>release(&current).unwrap()){continue;}
                let path=match install(&opts,&next,&public){
                    Ok(path)=>path,Err(e)=>{eprintln!("Keeping Worker {current}: {e}");continue;}
                };
                if let Err(err)=preflight(&path,&next).await{
                    eprintln!("Keeping Worker {current}: {err}");rejected=Some(next);continue;
                }
                let permit=match poll(&client,&url,&token,id,Some(&next)).await{
                    Ok(p)=>p,Err(e)=>{eprintln!("Upgrade not authorized: {e}");continue;}
                };
                if !permit.restart || permit.target.as_ref()!=Some(&next){continue;}
                child.kill().await?;
                id=Uuid::new_v4();
                match launch(&opts,&path,id){
                    Ok(new)=>{
                        child=new;
                        fallback=Some(current);
                        current=next;
                    }
                    Err(e)=>{
                        eprintln!("Launch failed, reverting to {current}: {e}");
                        rejected=Some(next);
                        child=launch(&opts,&install(&opts,&current,&public)?,id)?;
                    }
                }
                confirmed=false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_package_binds_the_platform_version_and_payload() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let private = root.join("key");
        let public = root.join("pub");
        keygen(&private, &public).unwrap();
        assert!(keygen(&private, &public).is_err());
        let bin = root.join("fixture");
        fs::write(&bin, b"sample binary").unwrap();
        let platform = platform();
        publish(Publish {
            repository: root.into(),
            private,
            binary: Some(bin),
            platform: Some(platform.clone()),
            release_version: Some("1.0.0".into()),
        })
        .unwrap();
        let dir = root.join(&platform).join("1.0.0");
        let key = fs::read(public).unwrap();
        assert!(checked(&dir, &platform, "1.0.0", &key).is_ok());
        assert!(checked(&dir, &platform, "1.0.1", &key).is_err());
        assert!(checked(&dir, &platform, "1.0.0", &[1; 32]).is_err());
        assert!(release("../1.0.0").is_err());
        fs::write(dir.join(binary(&platform)), b"modified binary").unwrap();
        assert!(checked(&dir, &platform, "1.0.0", &key).is_err());
    }
}
