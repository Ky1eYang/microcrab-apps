//! `tower::Service<Uri>` connector opening gRPC HTTP/2 streams over SSH `exec` stdio channels.
use crate::{SshError, trust::SshClientHandler};
use hyper_util::rt::TokioIo;
use russh::{
    ChannelStream,
    client::{Handle, Msg},
};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tonic::transport::Uri;
use tower::Service;

pub(crate) fn validate_remote_arg(arg: &str, is_windows: bool) -> Result<(), SshError> {
    if arg.is_empty() {
        return Err(SshError::InvalidConfig(
            "remote SSH argument must not be empty".into(),
        ));
    }
    if arg.contains('\0') || arg.contains('\r') || arg.contains('\n') {
        return Err(SshError::InvalidConfig(
            "remote SSH argument contains invalid control characters".into(),
        ));
    }
    if is_windows
        && arg.chars().any(|ch| {
            matches!(
                ch,
                '"' | '&' | '|' | '<' | '>' | '^' | '%' | '!' | ';' | '`' | '$'
            )
        })
    {
        return Err(SshError::InvalidConfig(
            "Windows SSH argument contains unsupported shell metacharacters".into(),
        ));
    }
    Ok(())
}

pub(crate) fn try_quote_remote_arg(arg: &str, is_windows: bool) -> Result<String, SshError> {
    validate_remote_arg(arg, is_windows)?;
    if is_windows {
        // Double trailing backslashes before closing `"` for MSVCRT CommandLineToArgvW.
        let trailing_backslashes = arg.chars().rev().take_while(|&c| c == '\\').count();
        let extra = "\\".repeat(trailing_backslashes);
        Ok(format!("\"{arg}{extra}\""))
    } else {
        let escaped = arg.replace('\'', "'\\''");
        Ok(format!("'{escaped}'"))
    }
}

/// Connector for `tonic::transport::Endpoint::connect_with_connector` that opens
/// a fresh `<remote_binary> proxy --state-dir <state_dir>` SSH exec stream per HTTP/2 connection.
#[derive(Clone)]
pub struct SshExecConnector {
    handle: Arc<Handle<SshClientHandler>>,
    remote_binary: String,
    state_dir: String,
    is_windows: bool,
}

impl SshExecConnector {
    pub fn new(
        handle: Arc<Handle<SshClientHandler>>,
        remote_binary: impl Into<String>,
        state_dir: impl Into<String>,
        is_windows: bool,
    ) -> Self {
        Self {
            handle,
            remote_binary: remote_binary.into(),
            state_dir: state_dir.into(),
            is_windows,
        }
    }

    pub fn try_proxy_command(&self) -> Result<String, SshError> {
        Ok(format!(
            "{} proxy --state-dir {}",
            try_quote_remote_arg(&self.remote_binary, self.is_windows)?,
            try_quote_remote_arg(&self.state_dir, self.is_windows)?,
        ))
    }
}

impl Service<Uri> for SshExecConnector {
    type Response = TokioIo<ChannelStream<Msg>>;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _uri: Uri) -> Self::Future {
        let handle = Arc::clone(&self.handle);
        let command_res = self.try_proxy_command();
        Box::pin(async move {
            let command = command_res
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err.to_string()))?;
            let channel = handle
                .channel_open_session()
                .await
                .map_err(|err| std::io::Error::other(format!("open SSH channel failed: {err}")))?;
            channel
                .exec(true, command)
                .await
                .map_err(|err| std::io::Error::other(format!("SSH exec proxy failed: {err}")))?;
            Ok(TokioIo::new(channel.into_stream()))
        })
    }
}
