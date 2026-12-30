use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufStream};
#[cfg(unix)]
use tokio::net::UnixStream as IpcStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient as IpcStream};

use crate::protocol::{Request, Response};

pub struct Client {
    stream: BufStream<IpcStream>,
    path: PathBuf,
}

impl Client {
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let primary_err = match connect_stream(&path).await {
            Ok(stream) => {
                return Ok(Self {
                    stream: BufStream::new(stream),
                    path,
                });
            }
            Err(e) => e,
        };
        // Accept before emit (design §5 P6, C8): when nothing listens on the
        // new Open Dash socket/pipe, fall back to the legacy Pi Dash sibling
        // so a new desktop or CLI still reaches an older runner (e.g. 0.1.39).
        // Security errors (such as an untrusted Windows pipe owner) and busy
        // pipes never fall back, and a non-absent error on the legacy endpoint
        // is surfaced rather than hidden behind the primary NotFound.
        if is_endpoint_absent(&primary_err)
            && let Some(legacy) = crate::legacy_socket_path(&path)
        {
            match connect_stream(&legacy).await {
                Ok(stream) => {
                    return Ok(Self {
                        stream: BufStream::new(stream),
                        path: legacy,
                    });
                }
                Err(legacy_err) if !is_endpoint_absent(&legacy_err) => {
                    return Err(legacy_err).with_context(|| {
                        format!("connecting to runner IPC at {}", endpoint_display(&legacy))
                    });
                }
                Err(_) => {}
            }
        }
        Err(primary_err)
            .with_context(|| format!("connecting to runner IPC at {}", endpoint_display(&path)))
    }

    pub async fn call(&mut self, req: Request) -> Result<Response> {
        let mut line = serde_json::to_vec(&req)?;
        line.push(b'\n');
        self.stream.write_all(&line).await?;
        self.stream.flush().await?;
        let mut buf = String::new();
        let n = self.stream.read_line(&mut buf).await?;
        if n == 0 {
            anyhow::bail!("daemon closed IPC at {:?}", self.path);
        }
        let resp: Response = serde_json::from_str(buf.trim())?;
        Ok(resp)
    }

    /// Read streaming responses (used by subscribe-style requests).
    pub async fn read_next(&mut self) -> Result<Option<Response>> {
        let mut buf = String::new();
        let n = self.stream.read_line(&mut buf).await?;
        if n == 0 {
            return Ok(None);
        }
        let resp: Response = serde_json::from_str(buf.trim())?;
        Ok(Some(resp))
    }
}

/// Convenience that returns a reader half bound to the same stream.
pub fn reader_from(stream: IpcStream) -> BufReader<IpcStream> {
    BufReader::new(stream)
}

#[cfg(unix)]
async fn connect_stream(path: &Path) -> std::io::Result<IpcStream> {
    IpcStream::connect(path).await
}

/// Every pipe instance busy (another client holds the free one) is
/// transient: retry for a short while instead of reporting "no daemon".
///
/// The pipe namespace is machine-wide, so an opened pipe is only used once
/// its owner is confirmed to be the current user (PIDESKAPP-152).
#[cfg(windows)]
async fn connect_stream(path: &Path) -> std::io::Result<IpcStream> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let name = crate::windows_pipe_name(path);
    let mut attempts = 0;
    loop {
        match ClientOptions::new().open(&name) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 40 => {
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Ok(pipe) => {
                crate::windows_pipe::verify_pipe_owner(&pipe, &name)?;
                return Ok(pipe);
            }
            Err(e) => return Err(e),
        }
    }
}

fn is_endpoint_absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

#[cfg(unix)]
fn endpoint_display(path: &Path) -> String {
    format!("{path:?}")
}

#[cfg(windows)]
fn endpoint_display(path: &Path) -> String {
    crate::windows_pipe_name(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::UnixListener;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("opendash-ipc-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spawn_ack_server(path: &Path) -> (tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
        let listener = UnixListener::bind(path).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let mut buf = BufStream::new(stream);
            let mut line = String::new();
            let _ = buf.read_line(&mut line).await;
            let mut out = serde_json::to_vec(&Response::Ack).unwrap();
            out.push(b'\n');
            let _ = buf.write_all(&out).await;
            let _ = buf.flush().await;
        });
        (handle, hits)
    }

    #[tokio::test]
    async fn connects_to_primary_opendash_socket() {
        let dir = temp_dir("primary");
        let primary = crate::socket_path(&dir);
        let (server, hits) = spawn_ack_server(&primary);

        let mut client = Client::connect(&primary).await.unwrap();
        assert_eq!(client.path, primary);
        assert!(matches!(
            client.call(Request::Hello).await.unwrap(),
            Response::Ack
        ));
        server.await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn falls_back_to_legacy_socket_when_primary_missing() {
        let dir = temp_dir("fallback-missing");
        let primary = crate::socket_path(&dir);
        let legacy = crate::legacy_socket_path(&primary).unwrap();
        let (server, hits) = spawn_ack_server(&legacy);

        let mut client = Client::connect(&primary).await.unwrap();
        assert_eq!(client.path, legacy);
        assert!(matches!(
            client.call(Request::Hello).await.unwrap(),
            Response::Ack
        ));
        server.await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn falls_back_to_legacy_socket_when_primary_is_stale() {
        let dir = temp_dir("fallback-stale");
        let primary = crate::socket_path(&dir);
        let legacy = crate::legacy_socket_path(&primary).unwrap();
        // Bind and immediately drop primary so it exists on disk with no
        // listener (ConnectionRefused), simulating a crashed new runner while
        // an older runner listens on the legacy socket.
        let stale = UnixListener::bind(&primary).unwrap();
        drop(stale);
        let (server, hits) = spawn_ack_server(&legacy);

        let mut client = Client::connect(&primary).await.unwrap();
        assert_eq!(client.path, legacy);
        assert!(matches!(
            client.call(Request::Hello).await.unwrap(),
            Response::Ack
        ));
        server.await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prefers_primary_when_both_sockets_listen() {
        let dir = temp_dir("prefer-primary");
        let primary = crate::socket_path(&dir);
        let legacy = crate::legacy_socket_path(&primary).unwrap();
        let (primary_srv, primary_hits) = spawn_ack_server(&primary);
        let (legacy_srv, legacy_hits) = spawn_ack_server(&legacy);

        let mut client = Client::connect(&primary).await.unwrap();
        assert_eq!(client.path, primary);
        assert!(matches!(
            client.call(Request::Hello).await.unwrap(),
            Response::Ack
        ));
        primary_srv.await.unwrap();
        legacy_srv.abort();
        assert_eq!(primary_hits.load(Ordering::SeqCst), 1);
        assert_eq!(legacy_hits.load(Ordering::SeqCst), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reports_primary_not_found_when_neither_socket_exists() {
        let dir = temp_dir("neither");
        let primary = crate::socket_path(&dir);
        let err = Client::connect(&primary)
            .await
            .err()
            .expect("connect should fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("opendash.sock"), "{msg}");
        let is_not_found = err
            .chain()
            .filter_map(|c| c.downcast_ref::<std::io::Error>())
            .any(|io| io.kind() == std::io::ErrorKind::NotFound);
        assert!(is_not_found, "expected NotFound in error chain: {msg}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn explicit_legacy_or_custom_socket_does_not_fall_back() {
        let dir = temp_dir("no-fallback");
        let primary = crate::socket_path(&dir);
        let legacy = crate::legacy_socket_path(&primary).unwrap();
        let (primary_srv, primary_hits) = spawn_ack_server(&primary);

        // Asking specifically for the legacy socket does not redirect to primary.
        assert!(Client::connect(&legacy).await.is_err());
        // Asking for a custom socket does not fall back either.
        assert!(Client::connect(dir.join("custom.sock")).await.is_err());
        primary_srv.abort();
        assert_eq!(primary_hits.load(Ordering::SeqCst), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
