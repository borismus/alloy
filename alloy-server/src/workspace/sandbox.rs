//! The VM a workspace runs in. [`AppleContainer`] uses Apple's `container`
//! tool: one lightweight Linux VM per workspace turn, made fresh from the
//! image, with the task's own folders as its only shared ones. Tests use a
//! fake.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use tokio::process::Command;

/// The image every workspace VM runs: the agent CLIs, git, gh, Python, Rust
/// and a C compiler, the everyday command-line tools, and a headless Chromium with Playwright (so an
/// agent can check a page it made without downloading a browser each turn), as
/// a non-root user. Each VM starts from a copy of it, so what's in it takes
/// disk once, not once a task. What the agent installs itself (pip, npm,
/// cargo, go, uv) goes under /work, the one folder kept between turns, so
/// it's installed once a task, not once a turn. Rust's toolchain is in the
/// image, so it isn't one copy a task; one a repository pins is installed
/// for the turn. Bump [`IMAGE`]'s
/// tag whenever this changes, so existing installs build the new one.
const BASE_IMAGE: &str = "node:24-slim";
const DOCKERFILE: &str = r#"FROM node:24-slim
RUN apt-get update && apt-get install -y --no-install-recommends git ca-certificates curl \
    python3 python3-pip python3-venv ripgrep jq unzip procps less file \
    build-essential pkg-config libssl-dev \
 && curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg -o /usr/share/keyrings/githubcli-archive-keyring.gpg \
 && echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main" > /etc/apt/sources.list.d/github-cli.list \
 && apt-get update && apt-get install -y --no-install-recommends gh \
 && rm -rf /var/lib/apt/lists/*
RUN npm install -g @anthropic-ai/claude-code playwright --no-audit --no-fund --loglevel=error
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/playwright NODE_PATH=/usr/local/lib/node_modules
RUN playwright install --with-deps --only-shell chromium && rm -rf /var/lib/apt/lists/* \
 && ln -s /opt/playwright/chromium_headless_shell-*/chrome-*/chrome-headless-shell /usr/local/bin/chromium \
 && chromium --version
RUN useradd -m -u 1001 agent && mkdir /work && chown agent /work
ENV RUSTUP_HOME=/usr/local/rustup
RUN curl -fsSL https://sh.rustup.rs | CARGO_HOME=/usr/local/cargo sh -s -- -y --profile minimal \
    --component clippy,rustfmt --no-modify-path \
 && chown -R agent /usr/local/rustup /usr/local/cargo && /usr/local/cargo/bin/rustc --version
ENV XDG_CACHE_HOME=/work/.cache XDG_DATA_HOME=/work/.local/share XDG_BIN_HOME=/work/.local/bin npm_config_cache=/work/.cache/npm NPM_CONFIG_PREFIX=/work/.local \
    PYTHONUSERBASE=/work/.local PIP_BREAK_SYSTEM_PACKAGES=1 \
    CARGO_HOME=/work/.cargo GOPATH=/work/.go \
    NODE_PATH=/work/.local/lib/node_modules:/usr/local/lib/node_modules \
    PATH=/work/.local/bin:/work/.cargo/bin:/work/.go/bin:/usr/local/cargo/bin:$PATH
USER agent
WORKDIR /work
"#;
const IMAGE_NAME: &str = "alloy-workspace";
const IMAGE: &str = "alloy-workspace:6";
/// Memory for one VM: enough for a dependency install and a build.
const MEMORY: &str = "4g";
/// Where Playwright keeps browsers in a VM: the image's, linked, and any a
/// project's own Playwright version downloads. Under `.cache`, so the idle
/// sweep clears the downloads.
const BROWSERS: &str = "/work/.cache/ms-playwright";

/// Runs workspace VMs.
#[async_trait]
pub trait Sandbox: Send + Sync {
    /// Whether VMs can run here. The error says why not, for the user.
    async fn available(&self) -> Result<(), String>;
    /// Start the VM `name`, fresh from the image, sharing only `mounts`
    /// (a folder on this machine, and where the VM sees it), which are
    /// created if missing. Nothing else of this machine is reachable.
    async fn start(&self, name: &str, mounts: &[(&Path, &str)]) -> Result<(), String>;
    /// A command that runs `argv` in the running VM `name`, in `/work`, with
    /// the variables in `env_files` (paths on this machine, read by the
    /// launcher, so secrets never appear on a command line) and `env`.
    fn exec(&self, name: &str, env_files: &[PathBuf], env: &[(&str, &str)], argv: &[String]) -> Command;
    /// Stop the VM `name`, ending everything running in it, and delete it:
    /// only the shared folders outlive a turn.
    async fn stop(&self, name: &str);
    /// Delete stopped workspace VMs. A turn deletes its own VM, so one that
    /// is left was from a crash or an older Alloy, and only takes up disk.
    /// Running ones are left alone: another Alloy here may be using them.
    async fn sweep(&self);
}

/// The sandbox Alloy runs workspaces in.
pub fn apple_container() -> Arc<dyn Sandbox> {
    static REAL: LazyLock<Arc<AppleContainer>> = LazyLock::new(|| Arc::new(AppleContainer::new()));
    REAL.clone()
}

/// Apple's `container` tool (macOS 26 or later, Apple silicon).
pub struct AppleContainer {
    binary: String,
    /// One image build at a time.
    building: tokio::sync::Mutex<()>,
    /// The last availability check: every chat turn asks, to decide whether
    /// to offer the tool, so the answer is kept for a minute.
    checked: std::sync::Mutex<Option<(std::time::Instant, Result<(), String>)>>,
}

impl AppleContainer {
    fn new() -> Self {
        // A Finder-launched app doesn't get the shell's PATH.
        let binary = ["/usr/local/bin/container", "/opt/homebrew/bin/container"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .unwrap_or("container")
            .to_string();
        Self {
            binary,
            building: Default::default(),
            checked: Default::default(),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        cmd
    }

    /// Run a `container` subcommand to its end.
    async fn run(&self, args: &[&str]) -> Result<String, String> {
        let output = self
            .command()
            .args(args)
            .output()
            .await
            .map_err(|e| format!("couldn't run `{}`: {e}", self.binary))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: Vec<&str> = stderr.trim().lines().rev().take(5).collect();
            Err(format!(
                "`container {}` failed: {}",
                args.first().copied().unwrap_or_default(),
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            ))
        }
    }

    /// Build [`IMAGE`] unless it's already here, then delete the builder
    /// and the images it replaces, which would otherwise keep gigabytes.
    async fn ensure_image(&self) -> Result<(), String> {
        let _building = self.building.lock().await;
        if self.run(&["image", "inspect", IMAGE]).await.is_ok() {
            return Ok(());
        }
        tracing::info!("building the workspace image {IMAGE}");
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join("Dockerfile"), DOCKERFILE).map_err(|e| e.to_string())?;
        let context = dir.path().to_string_lossy().into_owned();
        let built = self.run(&["build", "-t", IMAGE, &context]).await;
        // The builder is a VM of its own, with its build cache on its disk.
        let _ = self.run(&["builder", "stop"]).await;
        let _ = self.run(&["builder", "delete"]).await;
        built?;
        if let Ok(images) = self.run(&["image", "list"]).await {
            for old in older_images(&images) {
                let _ = self.run(&["image", "delete", &old]).await;
            }
        }
        // The base image is only needed to build, and it unpacks for every
        // CPU type it's published for: about a gigabyte. A rebuild pulls it.
        let _ = self.run(&["image", "delete", BASE_IMAGE]).await;
        Ok(())
    }

    /// Whether the `container` service is running here.
    async fn check(&self) -> Result<(), String> {
        match self.run(&["system", "status"]).await {
            Ok(status) if status.contains("running") => Ok(()),
            _ => Err("VM threads run on Apple's `container` tool, and it isn't available here. \
                      Install it from https://github.com/apple/container and run \
                      `container system start`. Alloy never runs a VM thread without a VM."
                .into()),
        }
    }
}

#[async_trait]
impl Sandbox for AppleContainer {
    async fn available(&self) -> Result<(), String> {
        if let Some((at, result)) = self.checked.lock().unwrap().clone() {
            if at.elapsed() < std::time::Duration::from_secs(60) {
                return result;
            }
        }
        let result = self.check().await;
        *self.checked.lock().unwrap() = Some((std::time::Instant::now(), result.clone()));
        result
    }

    async fn start(&self, name: &str, mounts: &[(&Path, &str)]) -> Result<(), String> {
        self.ensure_image().await?;
        // One left by a turn that never reached its stop, such as a crash.
        let _ = self.run(&["delete", "--force", name]).await;
        // `--init` puts a real init at PID 1 to reap orphaned processes. With
        // `sleep` there, every process a build or test left behind stayed a
        // zombie, and tests that wait for one to be reaped failed.
        let mut args: Vec<String> = ["run", "-d", "--init", "--name", name, "-m", MEMORY].map(str::to_string).to_vec();
        for (folder, guest) in mounts {
            std::fs::create_dir_all(folder).map_err(|e| format!("couldn't create {}: {e}", folder.display()))?;
            args.push("-v".into());
            args.push(format!("{}:{guest}", folder.display()));
        }
        args.extend([IMAGE, "sleep", "infinity"].map(str::to_string));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args).await?;
        // Playwright looks for browsers in /work, so a project pinned to
        // another Playwright can download the browser it wants and keep it;
        // the image's own are linked in, so the usual one needs no download.
        let link = format!(
            "mkdir -p {BROWSERS} && for d in /opt/playwright/*; do \
             [ -e \"{BROWSERS}/${{d##*/}}\" ] || ln -s \"$d\" {BROWSERS}/; done"
        );
        self.run(&["exec", name, "sh", "-c", &link]).await.map(|_| ())
    }

    fn exec(&self, name: &str, env_files: &[PathBuf], env: &[(&str, &str)], argv: &[String]) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.arg("exec").arg("-i");
        cmd.arg("-e").arg(format!("PLAYWRIGHT_BROWSERS_PATH={BROWSERS}"));
        for file in env_files {
            cmd.arg("--env-file").arg(file);
        }
        for (key, value) in env {
            cmd.arg("-e").arg(format!("{key}={value}"));
        }
        cmd.arg("-w").arg("/work").arg(name).args(argv);
        cmd
    }

    async fn stop(&self, name: &str) {
        if let Err(e) = self.run(&["delete", "--force", name]).await {
            tracing::warn!("workspace {name}: {e}");
        }
    }

    async fn sweep(&self) {
        if self.check().await.is_err() {
            return;
        }
        let Ok(list) = self.run(&["list", "--all"]).await else { return };
        for name in stopped_workspace_vms(&list) {
            tracing::info!("deleting the leftover VM {name}");
            let _ = self.run(&["delete", &name]).await;
        }
    }
}

/// Stopped workspace VMs in `container list --all` output.
fn stopped_workspace_vms(list: &str) -> Vec<String> {
    list.lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let name = *cols.first()?;
            (name.starts_with("alloy-ws-") && cols.contains(&"stopped")).then(|| name.to_string())
        })
        .collect()
}

/// Workspace images in `container image list` output other than [`IMAGE`].
fn older_images(list: &str) -> Vec<String> {
    list.lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let (name, tag) = (cols.next()?, cols.next()?);
            let image = format!("{name}:{tag}");
            (name == IMAGE_NAME && image != IMAGE).then_some(image)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_stopped_workspace_vms_are_swept() {
        let list = "ID                             IMAGE                                OS     ARCH   STATE    IP  CPUS  MEMORY   STARTED\n\
            alloy-ws-2026-12-23-2151-901e  docker.io/library/alloy-workspace:1  linux  arm64  stopped      4     4096 MB  2026-12-24T06:04:23Z\n\
            alloy-ws-2026-12-24-0101-aaaa  docker.io/library/alloy-workspace:4  linux  arm64  running  192.168.64.3/24  4  4096 MB  2026-12-24T07:18:15Z\n\
            buildkit                       ghcr.io/apple/container-builder-shim/builder:0.13.3  linux  arm64  stopped      2     2048 MB  x\n";
        assert_eq!(super::stopped_workspace_vms(list), vec!["alloy-ws-2026-12-23-2151-901e".to_string()]);
    }

    #[test]
    fn only_replaced_workspace_images_are_deleted() {
        let list = "NAME             TAG      DIGEST\nalloy-workspace  1        2b50ea519289\n\
                    alloy-workspace  6        aaaaaaaaaaaa\nnode             24-slim  57701ab7c5e9\n";
        assert_eq!(super::IMAGE, "alloy-workspace:6");
        assert_eq!(super::older_images(list), vec!["alloy-workspace:1".to_string()]);
    }
}
