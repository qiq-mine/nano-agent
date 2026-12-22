#![allow(dead_code)]

use std::process::Stdio;
use std::time::Duration;

use nano_mcp::McpStdioConfig;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

pub const MOCK_SERVER_BIN: &str = env!("CARGO_BIN_EXE_nano-mcp-mock-server");

pub fn mock_stdio_transport() -> McpStdioConfig {
    McpStdioConfig::new(MOCK_SERVER_BIN)
}

pub struct MockHttpServer {
    pub url: String,
    child: Child,
}

impl MockHttpServer {
    pub async fn start(expected_auth: Option<&str>) -> Self {
        Self::start_with_env(expected_auth, &[]).await
    }

    pub async fn start_with_env(expected_auth: Option<&str>, envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(MOCK_SERVER_BIN);
        command
            .arg("--http")
            .arg("127.0.0.1:0")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if let Some(expected_auth) = expected_auth {
            command.env("NANO_MCP_MOCK_EXPECTED_AUTH", expected_auth);
        }
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn mock http server");
        let stdout = child.stdout.take().expect("mock stdout");
        let mut lines = BufReader::new(stdout).lines();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("mock server startup timeout")
            .expect("mock server startup read")
            .expect("mock server startup line");
        let addr = line
            .strip_prefix("LISTENING ")
            .expect("mock server listening line")
            .trim()
            .to_owned();
        Self {
            url: format!("http://{addr}/mcp"),
            child,
        }
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}
