//! Best-effort "open this URL in the operator's default browser".
//!
//! Shared by `pidash auth login` (device-code approval page) and
//! `pidash runner add` (an agent's install page when the agent CLI is
//! missing). Opening a browser is never load-bearing — every caller also
//! prints the URL so a headless or locked-down box still gets a usable
//! link. An `Err` only means we couldn't even launch the platform handler.

use anyhow::{Context, Result};
use std::process::{Command, Stdio};

/// Spawn the platform's default URL handler for `url`. Returns as soon as
/// the handler process is launched — it does not wait for the browser to
/// finish opening. `Err` means the handler itself couldn't be started
/// (e.g. no `xdg-open` on a minimal Linux host); callers treat that as
/// "tell the user to open the link themselves".
pub fn open_url(url: &str) -> Result<()> {
    #[cfg(test)]
    if test_launches::record(url) {
        return Ok(());
    }
    let mut cmd = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("open");
        cmd.arg(url);
        cmd
    } else if cfg!(target_os = "windows") {
        let mut cmd = Command::new("rundll32");
        cmd.arg("url.dll,FileProtocolHandler").arg(url);
        cmd
    } else {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        cmd
    };
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    cmd.spawn().context("opening browser")?;
    Ok(())
}

/// Test seam: while a test is recording on this thread, [`open_url`] notes
/// the URL instead of starting a browser, so a test can check exactly what
/// a command would have opened.
#[cfg(test)]
pub(crate) mod test_launches {
    use std::cell::RefCell;

    thread_local! {
        static LAUNCHED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    /// Start recording on this thread (clearing anything recorded before).
    pub(crate) fn start() {
        LAUNCHED.with(|l| *l.borrow_mut() = Some(Vec::new()));
    }

    /// Stop recording and return every URL [`super::open_url`] was given.
    pub(crate) fn take() -> Vec<String> {
        LAUNCHED.with(|l| l.borrow_mut().take()).unwrap_or_default()
    }

    pub(super) fn record(url: &str) -> bool {
        LAUNCHED.with(|l| match l.borrow_mut().as_mut() {
            Some(urls) => {
                urls.push(url.to_string());
                true
            }
            None => false,
        })
    }
}
