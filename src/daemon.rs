use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use crate::layout::PorticoPaths;

#[derive(Debug, Serialize, Deserialize)]
enum DaemonRequest {
    Ping,
}

#[derive(Debug, Serialize, Deserialize)]
enum DaemonResponse {
    Pong,
    Error { message: String },
}

pub async fn run(paths: &PorticoPaths) -> Result<()> {
    if let Some(parent) = paths.daemon_socket_path().parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create daemon socket dir {}", parent.display()))?;
    }
    if paths.daemon_socket_path().exists() {
        let _ = std::fs::remove_file(paths.daemon_socket_path());
    }
    let listener = UnixListener::bind(paths.daemon_socket_path())
        .with_context(|| format!("bind {}", paths.daemon_socket_path().display()))?;
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .context("accept daemon connection")?;
        tokio::spawn(async move {
            let _ = handle_connection(&mut stream).await;
        });
    }
}

pub async fn ping(paths: &PorticoPaths) -> bool {
    let Ok(mut stream) = UnixStream::connect(paths.daemon_socket_path()).await else {
        return false;
    };
    let Ok(request) = serde_json::to_vec(&DaemonRequest::Ping) else {
        return false;
    };
    if stream.write_all(&request).await.is_err() {
        return false;
    }
    if stream.shutdown().await.is_err() {
        return false;
    }
    let mut response = Vec::new();
    if stream.read_to_end(&mut response).await.is_err() {
        return false;
    }
    matches!(
        serde_json::from_slice::<DaemonResponse>(&response),
        Ok(DaemonResponse::Pong)
    )
}

async fn handle_connection(stream: &mut UnixStream) -> Result<()> {
    let mut request = Vec::new();
    stream
        .read_to_end(&mut request)
        .await
        .context("read daemon request")?;
    let response = match serde_json::from_slice::<DaemonRequest>(&request) {
        Ok(DaemonRequest::Ping) => DaemonResponse::Pong,
        Err(err) => DaemonResponse::Error {
            message: err.to_string(),
        },
    };
    stream
        .write_all(&serde_json::to_vec(&response).context("serialize daemon response")?)
        .await
        .context("write daemon response")?;
    Ok(())
}
