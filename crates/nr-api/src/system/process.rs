use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::Mutex,
    time::timeout,
};

#[derive(Debug)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[async_trait::async_trait]
pub trait ProcessRunner: Send + Sync {
    fn find(&self, program: &str) -> Option<PathBuf>;
    async fn run(
        &self,
        program: &str,
        args: &[String],
        limit: Duration,
    ) -> Result<CommandOutput, String>;
    async fn spawn(&self, program: &str, args: &[String]) -> Result<u32, String>;
    async fn stop(&self, pid: u32) -> Result<(), String>;
}

#[derive(Default)]
pub struct TokioProcessRunner {
    children: Mutex<std::collections::HashMap<u32, Child>>,
}

#[async_trait::async_trait]
impl ProcessRunner for TokioProcessRunner {
    fn find(&self, program: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|path| path.join(program))
            .find(|path| path.is_file())
    }

    async fn run(
        &self,
        program: &str,
        args: &[String],
        limit: Duration,
    ) -> Result<CommandOutput, String> {
        let mut child = Command::new(program)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "stdout pipe unavailable".to_owned())?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| "stderr pipe unavailable".to_owned())?;
        let output = async {
            let stdout = async {
                let mut bytes = Vec::new();
                stdout
                    .read_to_end(&mut bytes)
                    .await
                    .map(|_| bytes)
                    .map_err(|error| error.to_string())
            };
            let stderr = async {
                let mut bytes = Vec::new();
                stderr
                    .read_to_end(&mut bytes)
                    .await
                    .map(|_| bytes)
                    .map_err(|error| error.to_string())
            };
            let (stdout, stderr, status) = tokio::join!(stdout, stderr, child.wait());
            let output = CommandOutput {
                stdout: stdout?,
                stderr: stderr?,
            };
            let status = status.map_err(|error| error.to_string())?;
            if status.success() {
                Ok(output)
            } else {
                Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
            }
        };
        timeout(limit, output)
            .await
            .map_err(|_| "command timed out".to_owned())?
    }

    async fn spawn(&self, program: &str, args: &[String]) -> Result<u32, String> {
        let child = Command::new(program)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(false)
            .spawn()
            .map_err(|error| error.to_string())?;
        let pid = child
            .id()
            .ok_or_else(|| "spawned process has no pid".to_owned())?;
        self.children.lock().await.insert(pid, child);
        Ok(pid)
    }

    async fn stop(&self, pid: u32) -> Result<(), String> {
        if let Some(mut child) = self.children.lock().await.remove(&pid) {
            child.kill().await.map_err(|error| error.to_string())?;
            let _ = child.wait().await;
            return Ok(());
        }
        #[cfg(unix)]
        let status = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
        #[cfg(windows)]
        let status = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
            .await;
        status
            .map_err(|error| error.to_string())
            .and_then(|status| {
                status
                    .success()
                    .then_some(())
                    .ok_or_else(|| "process stop failed".to_owned())
            })
    }
}

pub fn default_runner() -> Arc<dyn ProcessRunner> {
    Arc::new(TokioProcessRunner::default())
}
