//! Docker/Podman backend for `rusty-agent-sandbox`.
//!
//! **Status: stub.** [`ContainerExecutor::run_args`] builds the full hardened
//! `run` invocation from an [`ExecutionRequest`], and is tested. Actually
//! launching the container, streaming input files in, capping output and
//! collecting artifacts is not implemented yet, so
//! [`Executor::execute`] validates the request and then returns
//! [`SandboxError::Unsupported`].
//!
//! The hardening applied to every container:
//! - `--network none` (allow-lists are refused until an egress proxy exists);
//! - CPU, memory (swap included) and PID limits from [`ResourceLimits`];
//! - read-only root filesystem with a size-capped `tmpfs` working directory;
//! - all capabilities dropped, `no-new-privileges`, non-root user;
//! - no host environment, mounts or devices.

use async_trait::async_trait;
use rusty_agent_sandbox::{
    Capabilities, ExecutionOutput, ExecutionRequest, Executor, IsolationLevel, NetworkPolicy,
    ResourceLimits, SandboxError,
};

/// The container engine CLI to drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContainerRuntime {
    /// `docker`
    #[default]
    Docker,
    /// `podman`
    Podman,
}

impl ContainerRuntime {
    /// Name of the CLI binary.
    pub fn binary(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

/// Settings for [`ContainerExecutor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerConfig {
    /// Engine to use.
    pub runtime: ContainerRuntime,
    /// Image to run, ideally pinned by digest.
    pub image: String,
    /// `uid:gid` the workload runs as. Defaults to `nobody`.
    pub user: String,
    /// Working directory inside the container, backed by `tmpfs`.
    pub workdir: String,
    /// Size of the working directory `tmpfs`, in bytes.
    pub workdir_bytes: u64,
}

impl ContainerConfig {
    /// Config for `image` with hardened defaults.
    pub fn new(image: impl Into<String>) -> Self {
        Self {
            runtime: ContainerRuntime::default(),
            image: image.into(),
            user: "65534:65534".into(),
            workdir: "/workspace".into(),
            workdir_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Runs each request in a fresh, single-use Docker or Podman container.
#[derive(Debug, Clone)]
pub struct ContainerExecutor {
    config: ContainerConfig,
}

impl ContainerExecutor {
    /// Create an executor. Does not contact the engine.
    pub fn new(config: ContainerConfig) -> Self {
        Self { config }
    }

    /// The executor's settings.
    pub fn config(&self) -> &ContainerConfig {
        &self.config
    }

    /// Arguments after the binary name for `<runtime> run ...`.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::InvalidRequest`] if the request is invalid, and
    /// [`SandboxError::Unsupported`] for a network allow-list.
    pub fn run_args(
        &self,
        request: &ExecutionRequest,
        container_name: &str,
    ) -> Result<Vec<String>, SandboxError> {
        request.validate()?;
        let ResourceLimits {
            cpu_millicores,
            memory_bytes,
            max_pids,
            network,
            ..
        } = &request.limits;
        if let NetworkPolicy::AllowList(_) = network {
            return Err(SandboxError::Unsupported(
                "network allow-lists need an egress proxy, which the container backend does not have yet".into(),
            ));
        }

        let cfg = &self.config;
        let mut args: Vec<String> = vec![
            "run".into(),
            "--rm".into(),
            "--name".into(),
            container_name.into(),
            "--network".into(),
            "none".into(),
            format!(
                "--cpus={}.{:03}",
                cpu_millicores / 1000,
                cpu_millicores % 1000
            ),
            format!("--memory={memory_bytes}b"),
            format!("--memory-swap={memory_bytes}b"),
            format!("--pids-limit={max_pids}"),
            "--read-only".into(),
            "--cap-drop=ALL".into(),
            "--security-opt=no-new-privileges".into(),
            "--user".into(),
            cfg.user.clone(),
            "--tmpfs".into(),
            format!("{}:rw,nosuid,nodev,size={}", cfg.workdir, cfg.workdir_bytes),
            "--workdir".into(),
            cfg.workdir.clone(),
        ];
        if request.stdin.is_some() {
            args.push("--interactive".into());
        }
        for (key, value) in &request.env {
            args.push("--env".into());
            args.push(format!("{key}={value}"));
        }
        args.push(cfg.image.clone());
        args.extend(request.command.iter().cloned());
        Ok(args)
    }
}

#[async_trait]
impl Executor for ContainerExecutor {
    fn name(&self) -> &str {
        self.config.runtime.binary()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            isolation: IsolationLevel::Container,
            network_allow_list: false,
        }
    }

    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionOutput, SandboxError> {
        // Validate fully so callers get real errors even from the stub.
        self.run_args(&request, "rusty-agent-validate")?;
        Err(SandboxError::Unsupported(
            "container execution is not implemented yet".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executor() -> ContainerExecutor {
        ContainerExecutor::new(ContainerConfig::new("python:3.12-slim"))
    }

    #[test]
    fn hardened_defaults() {
        let req = ExecutionRequest::new(["python3", "-c", "print(1)"]);
        let args = executor().run_args(&req, "job-1").unwrap();
        for expected in [
            "--rm",
            "none",
            "--cpus=1.000",
            "--memory=536870912b",
            "--memory-swap=536870912b",
            "--pids-limit=64",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "65534:65534",
        ] {
            assert!(args.iter().any(|a| a == expected), "missing {expected}");
        }
        let image = args.iter().position(|a| a == "python:3.12-slim").unwrap();
        assert_eq!(&args[image + 1..], ["python3", "-c", "print(1)"]);
        assert!(!args.iter().any(|a| a == "--interactive"));
    }

    #[test]
    fn fractional_cpu_and_env() {
        let mut req = ExecutionRequest::new(["true"]);
        req.limits.cpu_millicores = 250;
        req.env.insert("A".into(), "b c".into());
        req.stdin = Some(Vec::new());
        let args = executor().run_args(&req, "job").unwrap();
        assert!(args.iter().any(|a| a == "--cpus=0.250"));
        assert!(args.windows(2).any(|w| w == ["--env", "A=b c"]));
        assert!(args.iter().any(|a| a == "--interactive"));
    }

    #[test]
    fn refuses_allow_list() {
        let mut req = ExecutionRequest::new(["true"]);
        req.limits.network = NetworkPolicy::AllowList(vec!["pypi.org".into()]);
        assert!(matches!(
            executor().run_args(&req, "job"),
            Err(SandboxError::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn execute_validates_then_reports_unimplemented() {
        let exec = executor();
        let bad = ExecutionRequest::new(Vec::<String>::new());
        assert!(matches!(
            exec.execute(bad).await,
            Err(SandboxError::InvalidRequest(_))
        ));
        let ok = ExecutionRequest::new(["true"]);
        assert!(matches!(
            exec.execute(ok).await,
            Err(SandboxError::Unsupported(_))
        ));
    }

    #[test]
    fn podman_name() {
        let mut cfg = ContainerConfig::new("alpine");
        cfg.runtime = ContainerRuntime::Podman;
        assert_eq!(ContainerExecutor::new(cfg).name(), "podman");
    }
}
