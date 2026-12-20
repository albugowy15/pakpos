//! Wayland GPUI desktop shell (`store` model and `views`) plus shared
//! binary-crate concurrency, file-reading, and formatting helpers.

pub(crate) mod store;
pub(crate) mod views;

use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
};

use pakpos::config::SPEC_IMPORT_MAX_BYTES;
use tokio::sync::oneshot;

/// Sends a one-shot cancellation signal on explicit [`Self::cancel`] or `Drop`.
pub(crate) struct CancelSignal(Option<oneshot::Sender<()>>);

impl CancelSignal {
    pub(crate) const fn new(sender: oneshot::Sender<()>) -> Self {
        Self(Some(sender))
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

impl Drop for CancelSignal {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Spawns a dedicated named OS worker thread wired to a cancellation signal and
/// a oneshot completion receiver.
pub(crate) fn spawn_cancellable_worker<T: Send + 'static>(
    thread_name: &'static str,
    work: impl FnOnce(oneshot::Receiver<()>) -> T + Send + 'static,
) -> Result<(CancelSignal, oneshot::Receiver<T>), std::io::Error> {
    let (cancel_tx, cancel_rx) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            let result = work(cancel_rx);
            let _ = done_tx.send(result);
        })?;
    Ok((CancelSignal::new(cancel_tx), done_rx))
}

/// Runs `future` to completion on a dedicated current-thread Tokio runtime.
pub(crate) fn run_on_current_thread_tokio<F: Future>(
    future: F,
) -> Result<F::Output, std::io::Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(future))
}

/// Formats collection counts (`"3 requests, 2 folders, 1 variable"`), omitting
/// zero folders and zero variables.
pub(crate) fn format_collection_counts(
    requests: usize,
    folders: usize,
    variables: usize,
    separator: &str,
) -> String {
    let req_noun = if requests == 1 { "request" } else { "requests" };
    let mut details = vec![format!("{requests} {req_noun}")];
    if folders > 0 {
        let folder_noun = if folders == 1 { "folder" } else { "folders" };
        details.push(format!("{folders} {folder_noun}"));
    }
    if variables > 0 {
        let var_noun = if variables == 1 {
            "variable"
        } else {
            "variables"
        };
        details.push(format!("{variables} {var_noun}"));
    }
    details.join(separator)
}

/// Reads a local specification file after enforcing [`SPEC_IMPORT_MAX_BYTES`]
/// and returns `(contents, parent_directory)`.
pub(crate) fn read_spec_file(path: &Path) -> Result<(String, PathBuf), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if metadata.len() > SPEC_IMPORT_MAX_BYTES as u64 {
        return Err(format!(
            "The specification exceeds the {} MiB import limit.",
            SPEC_IMPORT_MAX_BYTES / (1024 * 1024)
        ));
    }
    let text = fs::read_to_string(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    let directory = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    Ok((text, directory))
}

/// Ephemeral directory removed on `Drop`, shared across unit and UI tests.
#[cfg(test)]
pub(crate) struct TestTempDir(PathBuf);

#[cfg(test)]
impl TestTempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
