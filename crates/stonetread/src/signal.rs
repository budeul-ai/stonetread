//! `shutdown_signal()`: what an application's server waits for before it calls
//! `Runtime::shutdown` (api.md "끝내기"; examples/server.md, operations.md "내릴 때").

/// Completes when the process is asked to stop: SIGTERM (what Kubernetes sends) or SIGINT
/// (Ctrl-C) on Unix, Ctrl-C on other platforms. The listeners are installed when the future is
/// first polled; a signal before that is not seen. A listener that cannot be installed is logged
/// (`warn`) and the other is still listened to; with none, the future never completes, so a
/// server is never stopped by mistake. Each call is a new future.
pub async fn shutdown_signal() {
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(%error, "Ctrl-C cannot be listened to");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(error) => {
                tracing::warn!(%error, "SIGTERM cannot be listened to");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    futures::future::select(std::pin::pin!(interrupt), std::pin::pin!(terminate)).await;
}
