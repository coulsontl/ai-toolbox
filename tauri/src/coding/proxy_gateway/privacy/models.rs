//! Optional local privacy model runtime (AstrLink Guard).
//!
//! Model files are downloaded from one pinned revision and verified against the
//! exact sizes and SHA-256 values below. Inference runs on a dedicated worker
//! thread that is started lazily on the first scan; scanned text never leaves
//! the process and errors never carry scanned text or model URLs.
//!
//! Request policy (see `docs/gateway-data-redaction.md`): a missing runtime or
//! model, a load failure, and an inference error are "broken" and block a live
//! request, while a scan that merely exceeds its budget is "busy": the request
//! keeps the spans it already has and continues with rule-based masking. The
//! worker always finishes the text it started and writes complete results to
//! the cross-request cache so the next turn can reuse them.
//!
//! The request path and the management commands share this module.

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokenizers::Tokenizer;
use tokio::io::AsyncWriteExt as _;

use super::model_cache::ModelCache;
use super::onnx_runtime;

pub(crate) const MODEL_NAME: &str = "astrlink-guard";
pub(crate) const MODEL_REVISION: &str = "7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4";
pub(crate) const DEFAULT_MIN_SCORE: f32 = 0.8;
pub(crate) const MIN_SCORE_FLOOR: f32 = 0.5;
/// Wait budget while the model is responsive. The user explicitly enabled the
/// model, so a long conversation may spend this much on a full scan.
pub(crate) const STRICT_SCAN_BUDGET: Duration = Duration::from_secs(15);
/// Wait budget inside the `BEHIND_DURATION` window after a timeout, so a slow
/// model cannot pile up requests.
pub(crate) const BEHIND_SCAN_BUDGET: Duration = Duration::from_secs(2);
pub(crate) const BEHIND_DURATION: Duration = Duration::from_secs(60);
/// Bound on queued scan jobs. A full queue is busy pressure, not a broken
/// model: further texts report `timed_out` instead of growing memory.
const MAX_PENDING_MODEL_JOBS: usize = 256;
/// Conservative budget for unit tests that exercise the store directly.
#[cfg(test)]
pub(crate) const DEFAULT_SCAN_BUDGET: Duration = BEHIND_SCAN_BUDGET;

static BEHIND_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// Record that a scan exceeded its budget. The next scans use the short budget
/// until a full scan succeeds again (Magpie `masking.go` behavior).
pub(crate) fn note_scan_timeout() {
    let mut behind = BEHIND_UNTIL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *behind = Some(Instant::now() + BEHIND_DURATION);
}

/// A complete scan (even one with zero spans) proves the model is responsive.
pub(crate) fn note_scan_success() {
    let mut behind = BEHIND_UNTIL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *behind = None;
}

/// Budget for the next scan, downgraded while the process is behind.
pub(crate) fn current_scan_budget() -> Duration {
    let mut behind = BEHIND_UNTIL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    next_scan_budget(&mut behind, Instant::now())
}

fn next_scan_budget(behind: &mut Option<Instant>, now: Instant) -> Duration {
    match *behind {
        Some(until) if until > now => BEHIND_SCAN_BUDGET,
        _ => {
            *behind = None;
            STRICT_SCAN_BUDGET
        }
    }
}

/// Test-only reset; the behind marker is process-wide by design.
#[cfg(test)]
pub(crate) fn reset_scan_pressure_for_tests() {
    *BEHIND_UNTIL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

const MODEL_URL_BASE: &str =
    "https://huggingface.co/QuantumNous/astrlink-guard/resolve/7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4/int8";

const MODEL_FILE_NAME: &str = "model_int8.onnx";
const MODEL_DATA_FILE_NAME: &str = "model_int8.onnx_data";
const TOKENIZER_FILE_NAME: &str = "tokenizer.json";

const TOTAL_MODEL_BYTES: u64 = 38_958_270;

const MAX_SCAN_TOKENS: usize = 131_072;
/// Longest byte prefix sent through the tokenizer. Larger texts keep the
/// spans found in the prefix and are reported as truncated.
const MAX_SCAN_TEXT_BYTES: usize = 512 * 1024;
const MAX_WINDOW_CONTENT_TOKENS: usize = 510;
const WINDOW_OVERLAP_TOKENS: usize = 128;
const WINDOW_STEP_TOKENS: usize = MAX_WINDOW_CONTENT_TOKENS - WINDOW_OVERLAP_TOKENS;
const IDLE_UNLOAD: Duration = Duration::from_secs(10 * 60);
const MAX_CONSECUTIVE_INFERENCE_ERRORS: u32 = 3;
const REPLY_GRACE: Duration = Duration::from_millis(500);

/// Fixed BIO label table, in the model's output order.
const LABELS: [&str; 21] = [
    "O",
    "B-email",
    "I-email",
    "B-phone",
    "I-phone",
    "B-account",
    "I-account",
    "B-payment_card",
    "I-payment_card",
    "B-ip_address",
    "I-ip_address",
    "B-url",
    "I-url",
    "B-common_secret",
    "I-common_secret",
    "B-private_address",
    "I-private_address",
    "B-private_date",
    "I-private_date",
    "B-private_person",
    "I-private_person",
];

struct ModelFileSpec {
    name: &'static str,
    bytes: u64,
    sha256: &'static str,
}

const MODEL_FILES: [ModelFileSpec; 3] = [
    ModelFileSpec {
        name: MODEL_FILE_NAME,
        bytes: 330_781,
        sha256: "0a070d3113615e33ba3b84d6bd486f663a377c04c4b056e7381732179f51832a",
    },
    ModelFileSpec {
        name: MODEL_DATA_FILE_NAME,
        bytes: 37_124_608,
        sha256: "0ba34216ceead01e0ae2dfd8e46d52b67e7aee80b04f722d9b758613a91c0067",
    },
    ModelFileSpec {
        name: TOKENIZER_FILE_NAME,
        bytes: 1_502_881,
        sha256: "0cf3b235ef125658015a6c8026a5fe6f28088bf825101a990ec18a10200feef4",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyModelState {
    Absent,
    Downloading,
    /// Model files are present but the ONNX Runtime library is missing. One
    /// download fills both, so the UI offers the same action.
    RuntimeMissing,
    Ready,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyModelStatus {
    pub model: String,
    pub revision: String,
    pub state: PrivacyModelState,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
    pub runtime_available: bool,
    /// Whether this platform has a pinned managed runtime download. When
    /// `false`, a missing runtime can only be supplied through
    /// `AI_TOOLBOX_ONNXRUNTIME_PATH` or a manually placed library.
    pub runtime_download_supported: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelSpan {
    /// UTF-8 byte offset into the scanned text.
    pub start: usize,
    pub end: usize,
    /// Placeholder kind. Built-in and model-plugin spans use the fixed
    /// uppercase kinds; rule-pack spans carry their declared category label.
    pub kind: String,
    pub score: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelScan {
    pub spans: Vec<ModelSpan>,
    pub timed_out: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub(crate) enum PrivacyModelError {
    #[error("model files are not downloaded")]
    NotDownloaded,
    #[error("onnx runtime is unavailable: {0}")]
    RuntimeUnavailable(String),
    #[error("model load failed: {0}")]
    Load(String),
    #[error("model inference failed: {0}")]
    Inference(String),
    #[error("model inference timed out")]
    Timeout,
    #[error("model download failed: {0}")]
    Download(String),
    #[error("model download already in progress")]
    DownloadBusy,
}

struct Job {
    text: String,
    min_score: f32,
    budget: Duration,
    reply: Sender<Result<ModelScan, PrivacyModelError>>,
}

struct Inner {
    /// `<privacy_models_dir>`: model files live in `model_dir`, the runtime in
    /// `runtime/`, and the cross-request cache snapshot in this directory.
    root: PathBuf,
    model_dir: PathBuf,
    cache: Arc<ModelCache>,
    /// Bounded worker queue. `SyncSender` is `Send` but not `Sync`, so it lives
    /// behind a mutex. `None` until the first scan: app startup spawns no
    /// privacy thread.
    jobs: Mutex<Option<SyncSender<Job>>>,
    db: Option<crate::db::SqliteDbState>,
    downloading: AtomicBool,
    progress: AtomicU64,
    error: Mutex<Option<String>>,
}

/// Handle to the optional local privacy model. Cloning shares the same worker.
#[derive(Clone)]
pub(crate) struct PrivacyModelStore {
    inner: Arc<Inner>,
}

impl PrivacyModelStore {
    /// `root` is the privacy models directory: model files are kept under
    /// `<root>/astrlink-guard`, the runtime under `<root>/runtime`, and the
    /// scan cache under `<root>/found-*.bin`.
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_db(root, None)
    }

    /// The shared gateway store carries the database so downloads honor the
    /// application proxy configuration.
    pub(crate) fn with_db(root: impl Into<PathBuf>, db: Option<crate::db::SqliteDbState>) -> Self {
        let root = root.into();
        let model_dir = root.join(MODEL_NAME);
        let cache = ModelCache::new(&root, MODEL_NAME, MODEL_REVISION);
        Self {
            inner: Arc::new(Inner {
                root,
                model_dir,
                cache,
                jobs: Mutex::new(None),
                db,
                downloading: AtomicBool::new(false),
                progress: AtomicU64::new(0),
                error: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn status(&self) -> PrivacyModelStatus {
        let downloading = self.inner.downloading.load(Ordering::Acquire);
        let error = self
            .inner
            .error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let model_ready = files_ready(&self.inner.model_dir);
        let runtime_ready = onnx_runtime::runtime_available(&self.inner.root);
        let state = if downloading {
            PrivacyModelState::Downloading
        } else if error.is_some() {
            PrivacyModelState::Error
        } else if model_ready && runtime_ready {
            PrivacyModelState::Ready
        } else if model_ready {
            // The files exist but the model cannot load; the download action
            // fills the runtime as well, so do not claim "ready".
            PrivacyModelState::RuntimeMissing
        } else {
            PrivacyModelState::Absent
        };
        let runtime_total = onnx_runtime::runtime_archive_total(&self.inner.root);
        let downloaded_bytes = if downloading {
            self.inner.progress.load(Ordering::Relaxed)
        } else {
            completed_file_bytes(&self.inner.model_dir)
                + onnx_runtime::runtime_archive_completed(&self.inner.root)
        };
        PrivacyModelStatus {
            model: MODEL_NAME.to_string(),
            revision: MODEL_REVISION.to_string(),
            state,
            downloaded_bytes,
            total_bytes: TOTAL_MODEL_BYTES + runtime_total,
            error,
            runtime_available: runtime_ready,
            runtime_download_supported: onnx_runtime::runtime_download_supported(),
        }
    }

    /// Download the pinned model files and, when the platform supports a
    /// managed runtime, the ONNX Runtime wheel.
    pub(crate) async fn download(&self) -> Result<(), PrivacyModelError> {
        if self
            .inner
            .downloading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PrivacyModelError::DownloadBusy);
        }
        self.inner.progress.store(
            completed_file_bytes(&self.inner.model_dir)
                + onnx_runtime::runtime_archive_completed(&self.inner.root),
            Ordering::Relaxed,
        );
        *self
            .inner
            .error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;

        let result = self.download_files().await;
        self.inner.downloading.store(false, Ordering::Release);
        let mut error = self
            .inner
            .error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &result {
            Ok(()) => {
                *error = None;
                self.inner.progress.store(
                    TOTAL_MODEL_BYTES + onnx_runtime::runtime_archive_total(&self.inner.root),
                    Ordering::Relaxed,
                );
            }
            Err(failure) => *error = Some(failure.to_string()),
        }
        result
    }

    pub(crate) fn scan_with_budget(
        &self,
        text: &str,
        min_score: f32,
        budget: Duration,
    ) -> Result<ModelScan, PrivacyModelError> {
        let mut scans = self.scan_batch_with_budget(&[text], min_score, budget)?;
        Ok(scans.remove(0))
    }

    /// Scan several texts under one deadline. Cross-request cache hits skip the
    /// worker entirely; a text that does not answer in time reports
    /// `timed_out` while the worker keeps scanning it and fills the cache for
    /// the next turn.
    pub(crate) fn scan_batch_with_budget(
        &self,
        texts: &[&str],
        min_score: f32,
        budget: Duration,
    ) -> Result<Vec<ModelScan>, PrivacyModelError> {
        if !files_ready(&self.inner.model_dir) {
            return Err(PrivacyModelError::NotDownloaded);
        }
        let deadline = Instant::now() + budget;
        let mut results: Vec<Option<ModelScan>> = (0..texts.len()).map(|_| None).collect();
        let mut pending = Vec::new();
        for (index, text) in texts.iter().enumerate() {
            if let Some(spans) = self.inner.cache.get(text) {
                results[index] = Some(ModelScan {
                    spans: threshold_spans(spans, min_score),
                    timed_out: false,
                    truncated: false,
                });
            } else {
                pending.push((index, *text));
            }
        }
        if pending.is_empty() {
            return Ok(results
                .into_iter()
                .map(|scan| scan.expect("every text was resolved"))
                .collect());
        }
        let sender = self.ensure_worker()?;
        // Enqueue every miss first. A caller that runs out of budget still
        // leaves the remaining texts with the worker, which finishes and caches
        // each one for the next request. A full queue is busy pressure: mark
        // the text `timed_out` instead of blocking or growing memory.
        let mut replies = Vec::with_capacity(pending.len());
        for (index, text) in pending {
            let (reply, response) = mpsc::channel();
            match sender.try_send(Job {
                text: text.to_string(),
                min_score,
                budget,
                reply,
            }) {
                Ok(()) => replies.push((index, response)),
                Err(TrySendError::Full(_)) => {
                    note_scan_timeout();
                    results[index] = Some(ModelScan {
                        spans: Vec::new(),
                        timed_out: true,
                        truncated: false,
                    });
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.reset_worker();
                    return Err(PrivacyModelError::Inference(
                        "privacy model worker is unavailable".into(),
                    ));
                }
            }
        }
        for (index, response) in replies {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                results[index] = Some(ModelScan {
                    spans: Vec::new(),
                    timed_out: true,
                    truncated: false,
                });
                continue;
            }
            match response.recv_timeout(remaining.saturating_add(REPLY_GRACE)) {
                Ok(result) => results[index] = Some(result?),
                Err(RecvTimeoutError::Timeout) => {
                    results[index] = Some(ModelScan {
                        spans: Vec::new(),
                        timed_out: true,
                        truncated: false,
                    })
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.reset_worker();
                    return Err(PrivacyModelError::Inference(
                        "privacy model worker stopped".into(),
                    ));
                }
            }
        }
        Ok(results
            .into_iter()
            .map(|scan| scan.expect("every text was resolved"))
            .collect())
    }

    fn ensure_worker(&self) -> Result<SyncSender<Job>, PrivacyModelError> {
        let mut jobs = self
            .inner
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sender) = jobs.as_ref() {
            return Ok(sender.clone());
        }
        let (sender, receiver) = mpsc::sync_channel(MAX_PENDING_MODEL_JOBS);
        let model_dir = self.inner.model_dir.clone();
        let runtime_root = self.inner.root.clone();
        let cache = self.inner.cache.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("privacy-model".into())
            .spawn(move || worker_loop(receiver, model_dir, runtime_root, cache))
        {
            log::warn!("Failed to start the privacy model worker: {error}");
            return Err(PrivacyModelError::Inference(
                "privacy model worker is unavailable".into(),
            ));
        }
        *jobs = Some(sender.clone());
        Ok(sender)
    }

    fn reset_worker(&self) {
        *self
            .inner
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    async fn download_files(&self) -> Result<(), PrivacyModelError> {
        let model_dir = self.inner.model_dir.clone();
        fs::create_dir_all(&model_dir).map_err(|error| {
            PrivacyModelError::Download(format!("could not create the model directory: {error}"))
        })?;
        let client = download_client(self.inner.db.as_ref()).await?;
        let mut completed = completed_file_bytes(&model_dir)
            + onnx_runtime::runtime_archive_completed(&self.inner.root);
        completed += onnx_runtime::ensure_downloaded(
            &self.inner.root,
            self.inner.db.as_ref(),
            &self.inner.progress,
            completed,
        )
        .await?;
        for file in &MODEL_FILES {
            let destination = model_dir.join(file.name);
            if file_size_matches(&destination, file.bytes) {
                completed += file.bytes;
                self.inner.progress.store(completed, Ordering::Relaxed);
                continue;
            }
            download_file(&client, &model_dir, file, completed, &self.inner.progress).await?;
            completed += file.bytes;
            self.inner.progress.store(completed, Ordering::Relaxed);
        }
        Ok(())
    }
}

async fn download_client(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<reqwest::Client, PrivacyModelError> {
    match db {
        Some(db) => crate::http_client::client_with_connect_and_total_timeout(db, 30, 600)
            .await
            .map_err(PrivacyModelError::Download),
        None => crate::http_client::create_client_with_env_proxy_and_connect_timeout(30, 600)
            .map_err(PrivacyModelError::Download),
    }
}

async fn download_file(
    client: &reqwest::Client,
    root: &Path,
    file: &ModelFileSpec,
    completed: u64,
    progress: &AtomicU64,
) -> Result<(), PrivacyModelError> {
    let part = root.join(format!("{}.part", file.name));
    let result = download_file_inner(client, file, &part, completed, progress).await;
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

async fn download_file_inner(
    client: &reqwest::Client,
    file: &ModelFileSpec,
    part: &Path,
    completed: u64,
    progress: &AtomicU64,
) -> Result<(), PrivacyModelError> {
    let mut response = client
        .get(format!("{MODEL_URL_BASE}/{}", file.name))
        .send()
        .await
        .map_err(download_request_error)?;
    if !response.status().is_success() {
        return Err(PrivacyModelError::Download(format!(
            "HTTP {} while fetching {}",
            response.status().as_u16(),
            file.name
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > file.bytes)
    {
        return Err(PrivacyModelError::Download(format!(
            "{} is larger than expected",
            file.name
        )));
    }
    let mut output = tokio::fs::File::create(part).await.map_err(|error| {
        PrivacyModelError::Download(format!("could not create {}: {error}", file.name))
    })?;
    let mut hasher = Sha256::new();
    let mut written = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(download_request_error)? {
        written += chunk.len() as u64;
        if written > file.bytes {
            return Err(PrivacyModelError::Download(format!(
                "{} is larger than expected",
                file.name
            )));
        }
        hasher.update(&chunk);
        output.write_all(&chunk).await.map_err(|error| {
            PrivacyModelError::Download(format!("could not write {}: {error}", file.name))
        })?;
        progress.store(completed + written, Ordering::Relaxed);
    }
    output.sync_all().await.map_err(|error| {
        PrivacyModelError::Download(format!("could not flush {}: {error}", file.name))
    })?;
    drop(output);
    if written != file.bytes {
        return Err(PrivacyModelError::Download(format!(
            "{} has an unexpected size",
            file.name
        )));
    }
    if !sha256_matches(hasher, file.sha256) {
        return Err(PrivacyModelError::Download(format!(
            "{} failed SHA-256 verification",
            file.name
        )));
    }
    let destination = part.with_file_name(file.name);
    if destination.exists() {
        tokio::fs::remove_file(&destination)
            .await
            .map_err(|error| {
                PrivacyModelError::Download(format!("could not replace {}: {error}", file.name))
            })?;
    }
    tokio::fs::rename(part, &destination)
        .await
        .map_err(|error| {
            PrivacyModelError::Download(format!("could not finalize {}: {error}", file.name))
        })
}

fn download_request_error(error: reqwest::Error) -> PrivacyModelError {
    // Never surface the signed redirect URL, its query, or body bytes.
    PrivacyModelError::Download(error.without_url().to_string())
}

fn file_size_matches(path: &Path, expected: u64) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() == expected)
        .unwrap_or(false)
}

fn sha256_matches(hasher: Sha256, expected: &str) -> bool {
    hex::encode(hasher.finalize()) == expected
}

fn completed_file_bytes(root: &Path) -> u64 {
    MODEL_FILES
        .iter()
        .filter(|file| file_size_matches(&root.join(file.name), file.bytes))
        .map(|file| file.bytes)
        .sum()
}

fn files_ready(root: &Path) -> bool {
    completed_file_bytes(root) == TOTAL_MODEL_BYTES
}

fn worker_loop(
    receiver: Receiver<Job>,
    model_dir: PathBuf,
    runtime_root: PathBuf,
    cache: Arc<ModelCache>,
) {
    let mut runtime: Option<ModelRuntime> = None;
    let mut consecutive_errors = 0_u32;
    loop {
        let job = if runtime.is_some() {
            match receiver.recv_timeout(IDLE_UNLOAD) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    runtime = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match receiver.recv() {
                Ok(job) => job,
                Err(_) => break,
            }
        };
        if runtime.is_none() {
            match ModelRuntime::load(&model_dir, &runtime_root) {
                Ok(loaded) => runtime = Some(loaded),
                Err(error) => {
                    let _ = job.reply.send(Err(error));
                    continue;
                }
            }
        }
        // The worker always finishes the text it started: a caller that ran
        // out of budget receives `timed_out`, while the complete result is
        // persisted for the next turn.
        let mut byte_truncated = false;
        let mut text = job.text.as_str();
        if text.len() > MAX_SCAN_TEXT_BYTES {
            let mut end = MAX_SCAN_TEXT_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text = &text[..end];
            byte_truncated = true;
        }
        let scan = runtime
            .as_mut()
            .expect("runtime was just loaded")
            .scan(text, job.budget);
        match &scan {
            Ok(result) => {
                consecutive_errors = 0;
                // Partial results are never cached under the full-text hash.
                if !result.truncated && !byte_truncated {
                    cache.remember(&job.text, &result.spans);
                }
            }
            Err(_) => {
                consecutive_errors += 1;
                if consecutive_errors >= MAX_CONSECUTIVE_INFERENCE_ERRORS {
                    runtime = None;
                    consecutive_errors = 0;
                }
            }
        }
        let reply = scan.map(|result| ModelScan {
            spans: threshold_spans(result.spans, job.min_score),
            timed_out: result.timed_out,
            truncated: result.truncated || byte_truncated,
        });
        let _ = job.reply.send(reply);
    }
}

struct ModelRuntime {
    tokenizer: Tokenizer,
    session: Session,
    start_token_id: u32,
    end_token_id: u32,
}

impl ModelRuntime {
    fn load(model_dir: &Path, runtime_root: &Path) -> Result<Self, PrivacyModelError> {
        let environment = shared_environment(runtime_root)?;
        let tokenizer =
            Tokenizer::from_file(model_dir.join(TOKENIZER_FILE_NAME)).map_err(|error| {
                PrivacyModelError::Load(format!("could not load the tokenizer: {error}"))
            })?;
        let start_token_id = tokenizer
            .token_to_id("<s>")
            .ok_or_else(|| PrivacyModelError::Load("the tokenizer has no <s> token".into()))?;
        let end_token_id = tokenizer
            .token_to_id("</s>")
            .ok_or_else(|| PrivacyModelError::Load("the tokenizer has no </s> token".into()))?;
        let session = Session::builder(&environment)
            .map_err(|error| {
                PrivacyModelError::Load(format!("could not create a session: {error}"))
            })?
            .commit_from_file(model_dir.join(MODEL_FILE_NAME))
            .map_err(|error| {
                PrivacyModelError::Load(format!("could not load the model: {error}"))
            })?;
        Ok(Self {
            tokenizer,
            session,
            start_token_id,
            end_token_id,
        })
    }

    /// Return raw (unthresholded and unmerged-by-kind-only) spans so the
    /// worker can persist them before applying the request threshold.
    fn scan(&mut self, text: &str, budget: Duration) -> Result<ModelScan, PrivacyModelError> {
        let encoding = self.tokenizer.encode(text, false).map_err(|error| {
            PrivacyModelError::Inference(format!("could not tokenize the text: {error}"))
        })?;
        let mut token_ids = encoding
            .get_ids()
            .iter()
            .map(|id| i64::from(*id))
            .collect::<Vec<_>>();
        let mut offsets = encoding.get_offsets().to_vec();
        let truncated = token_ids.len() > MAX_SCAN_TOKENS;
        if truncated {
            token_ids.truncate(MAX_SCAN_TOKENS);
            offsets.truncate(MAX_SCAN_TOKENS);
        }
        if token_ids.is_empty() {
            return Ok(ModelScan {
                spans: Vec::new(),
                timed_out: false,
                truncated,
            });
        }

        let started = Instant::now();
        let mut raw_spans = Vec::new();
        // The worker never abandons windows mid-text: finishing the current
        // text is what warms the cross-request cache for the next turn.
        for (start, end) in window_ranges(token_ids.len()) {
            raw_spans.extend(self.run_window(&token_ids[start..end], &offsets[start..end])?);
        }
        let spans = raw_spans
            .iter()
            .filter_map(map_raw_span)
            .collect::<Vec<_>>();
        let spans = merge_spans(spans);
        Ok(ModelScan {
            spans,
            timed_out: started.elapsed() >= budget,
            truncated,
        })
    }

    fn run_window(
        &mut self,
        token_ids: &[i64],
        offsets: &[(usize, usize)],
    ) -> Result<Vec<RawSpan>, PrivacyModelError> {
        let mut input_ids = Vec::with_capacity(token_ids.len() + 2);
        input_ids.push(i64::from(self.start_token_id));
        input_ids.extend_from_slice(token_ids);
        input_ids.push(i64::from(self.end_token_id));
        let length = input_ids.len();
        let attention_mask = vec![1_i64; length];
        let token_type_ids = vec![0_i64; length];
        let input_ids =
            Tensor::from_array(([1_usize, length], input_ids)).map_err(inference_error)?;
        let attention_mask =
            Tensor::from_array(([1_usize, length], attention_mask)).map_err(inference_error)?;
        let token_type_ids =
            Tensor::from_array(([1_usize, length], token_type_ids)).map_err(inference_error)?;
        let outputs = self
            .session
            .run(ort::inputs![
                "input_ids" => input_ids,
                "attention_mask" => attention_mask,
                "token_type_ids" => token_type_ids,
            ])
            .map_err(inference_error)?;
        let (shape, data) = outputs["logits"]
            .try_extract_tensor::<f32>()
            .map_err(inference_error)?;
        let vocabulary = LABELS.len();
        if shape.len() != 3
            || shape[0] != 1
            || shape[1] != length as i64
            || shape[2] != vocabulary as i64
            || data.len() != length * vocabulary
        {
            return Err(PrivacyModelError::Inference(format!(
                "unexpected logits shape {shape:?}"
            )));
        }
        let mut labels = Vec::with_capacity(offsets.len());
        for index in 0..offsets.len() {
            // Skip the leading `<s>` token; the trailing `</s>` is never read.
            let row = &data[(index + 1) * vocabulary..(index + 2) * vocabulary];
            labels.push(softmax_confidence(row));
        }
        Ok(decode_bio(&labels, offsets))
    }
}

fn inference_error(error: ort::Error) -> PrivacyModelError {
    PrivacyModelError::Inference(error.to_string())
}

/// The session environment may only be built once per process. Cache it on
/// first success; a failed attempt is retried on the next job.
fn shared_environment(runtime_root: &Path) -> Result<Environment, PrivacyModelError> {
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    let mut cached = ENVIRONMENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(environment) = cached.as_ref() {
        return Ok(environment.clone());
    }
    let library = onnx_runtime::runtime_library_path(runtime_root)?;
    let environment = ort::init_from(&library)
        .map_err(|error| PrivacyModelError::RuntimeUnavailable(error.to_string()))?
        .build()
        .map_err(|error| PrivacyModelError::RuntimeUnavailable(error.to_string()))?;
    *cached = Some(environment.clone());
    Ok(environment)
}

/// Content windows of at most 510 tokens with 128 tokens of overlap.
fn window_ranges(token_count: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    if token_count == 0 {
        return ranges;
    }
    let mut start = 0;
    loop {
        let end = (start + MAX_WINDOW_CONTENT_TOKENS).min(token_count);
        ranges.push((start, end));
        if end == token_count {
            break;
        }
        start += WINDOW_STEP_TOKENS;
    }
    ranges
}

#[derive(Debug, Clone, PartialEq)]
struct RawSpan {
    start: usize,
    end: usize,
    kind: &'static str,
    score: f32,
}

/// Stable softmax; returns the argmax label and its probability.
fn softmax_confidence(row: &[f32]) -> (u32, f32) {
    let maximum = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut sum = 0.0_f32;
    let mut best_label = 0_usize;
    let mut best_value = f32::NEG_INFINITY;
    for (index, value) in row.iter().copied().enumerate() {
        sum += (value - maximum).exp();
        if value > best_value {
            best_value = value;
            best_label = index;
        }
    }
    (best_label as u32, 1.0 / sum)
}

fn label_tag(label: u32) -> Option<(&'static str, bool)> {
    let label = *LABELS.get(label as usize)?;
    if label == "O" {
        return None;
    }
    let (prefix, kind) = label.split_once('-')?;
    match prefix {
        "B" => Some((kind, true)),
        "I" => Some((kind, false)),
        _ => None,
    }
}

/// Decode BIO labels over content tokens. Raw kinds are preserved so a
/// skipped kind (url/ip/date) cannot make a later `I-` continue the wrong span.
fn decode_bio(labels: &[(u32, f32)], offsets: &[(usize, usize)]) -> Vec<RawSpan> {
    let mut spans = Vec::new();
    let mut current: Option<RawSpan> = None;
    for ((label, probability), (start, end)) in labels.iter().zip(offsets.iter()) {
        if start == end {
            if let Some(span) = current.take() {
                spans.push(span);
            }
            continue;
        }
        match label_tag(*label) {
            None => {
                if let Some(span) = current.take() {
                    spans.push(span);
                }
            }
            Some((kind, is_begin)) => {
                let continues = !is_begin && current.as_ref().is_some_and(|span| span.kind == kind);
                if continues {
                    let span = current.as_mut().expect("continues implies a span");
                    span.end = *end;
                    span.score = span.score.min(*probability);
                } else {
                    if let Some(span) = current.take() {
                        spans.push(span);
                    }
                    current = Some(RawSpan {
                        start: *start,
                        end: *end,
                        kind,
                        score: *probability,
                    });
                }
            }
        }
    }
    if let Some(span) = current {
        spans.push(span);
    }
    spans
}

/// Magpie-compatible kind compression. Plugins may emit Magpie's canonical
/// labels (`private_phone`, `account_number`, `secret`, ...) instead of
/// AstrLink's raw ones; both spellings map to the same shared privacy kinds.
/// url/ip_address/private_date stay out of the model result.
pub(crate) fn mapped_kind(raw: &str) -> Option<&'static str> {
    match raw {
        "private_person" => Some("PRIVATE_PERSON"),
        "private_address" => Some("PRIVATE_ADDRESS"),
        "phone" | "private_phone" => Some("PHONE"),
        "email" | "private_email" => Some("EMAIL"),
        "account" | "account_number" | "payment_card" => Some("ACCOUNT"),
        "secret" | "common_secret" => Some("SECRET"),
        _ => None,
    }
}

fn map_raw_span(span: &RawSpan) -> Option<ModelSpan> {
    mapped_kind(span.kind).map(|kind| ModelSpan {
        start: span.start,
        end: span.end,
        kind: kind.to_string(),
        score: span.score,
    })
}

/// Merge overlapping windows. Spans are sorted by `(start, end)`; a same-kind
/// span that starts at or before the previous end is unioned with the maximum
/// score. Different-kind overlaps are preserved for phase 2.
fn merge_spans(mut spans: Vec<ModelSpan>) -> Vec<ModelSpan> {
    spans.sort_by_key(|span| (span.start, span.end));
    let mut merged: Vec<ModelSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut() {
            if last.kind == span.kind && span.start <= last.end {
                last.end = last.end.max(span.end);
                last.score = last.score.max(span.score);
                continue;
            }
        }
        merged.push(span);
    }
    merged
}

fn threshold_spans(spans: Vec<ModelSpan>, min_score: f32) -> Vec<ModelSpan> {
    let min_score = min_score.clamp(0.0, 1.0);
    spans
        .into_iter()
        .filter(|span| span.score >= min_score)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn label_id(label: &str) -> u32 {
        LABELS
            .iter()
            .position(|candidate| *candidate == label)
            .expect("known label") as u32
    }

    fn decoded(labels: &[(&str, f32)], offsets: &[(usize, usize)]) -> Vec<ModelSpan> {
        let labels = labels
            .iter()
            .map(|(label, score)| (label_id(label), *score))
            .collect::<Vec<_>>();
        decode_bio(&labels, offsets)
            .iter()
            .filter_map(map_raw_span)
            .collect()
    }

    fn span(kind: &'static str, start: usize, end: usize, score: f32) -> ModelSpan {
        ModelSpan {
            start,
            end,
            kind: kind.to_string(),
            score,
        }
    }

    fn write_sized_file(path: &Path, size: u64) {
        let file = File::create(path).expect("create file");
        file.set_len(size).expect("set length");
    }

    #[test]
    fn behind_window_uses_the_short_budget_until_it_expires() {
        reset_scan_pressure_for_tests();
        let now = Instant::now();
        let mut behind = None;
        assert_eq!(next_scan_budget(&mut behind, now), STRICT_SCAN_BUDGET);

        behind = Some(now + BEHIND_DURATION);
        assert_eq!(
            next_scan_budget(&mut behind, now + Duration::from_secs(30)),
            BEHIND_SCAN_BUDGET
        );

        // The window expires into the strict budget and clears itself.
        assert_eq!(
            next_scan_budget(&mut behind, now + BEHIND_DURATION),
            STRICT_SCAN_BUDGET
        );
        assert!(behind.is_none());

        // A complete scan clears any recorded pressure. The marker is
        // process-wide, so a parallel test may legitimately record a new
        // timeout right after; only the clearing behavior is asserted here.
        note_scan_success();
        reset_scan_pressure_for_tests();
    }

    #[test]
    fn window_ranges_cover_every_token_with_bounded_overlap() {
        assert!(window_ranges(0).is_empty());
        assert_eq!(window_ranges(1), vec![(0, 1)]);
        assert_eq!(window_ranges(510), vec![(0, 510)]);
        assert_eq!(window_ranges(511), vec![(0, 510), (382, 511)]);
        let ranges = window_ranges(1000);
        assert_eq!(ranges, vec![(0, 510), (382, 892), (764, 1000)]);
        assert!(ranges
            .iter()
            .all(|(start, end)| end > start && end - start <= MAX_WINDOW_CONTENT_TOKENS));
        assert_eq!(ranges.first().expect("first window").0, 0);
        assert_eq!(ranges.last().expect("last window").1, 1000);
        for pair in ranges.windows(2) {
            assert!(pair[1].0 <= pair[0].1);
        }
    }

    #[test]
    fn bio_decoding_merges_continues_breaks_and_opens_spans() {
        // B + I merge and the span score is the minimum token score.
        let spans = decoded(
            &[
                ("B-email", 0.9),
                ("I-email", 0.7),
                ("O", 0.99),
                ("I-phone", 0.6),
                ("I-phone", 0.8),
            ],
            &[(0, 5), (5, 10), (10, 11), (11, 16), (16, 21)],
        );
        assert_eq!(
            spans,
            vec![span("EMAIL", 0, 10, 0.7), span("PHONE", 11, 21, 0.6)]
        );

        // An `I-` of a different kind starts a new span instead of extending.
        let spans = decoded(&[("B-email", 0.9), ("I-phone", 0.8)], &[(0, 5), (5, 10)]);
        assert_eq!(
            spans,
            vec![span("EMAIL", 0, 5, 0.9), span("PHONE", 5, 10, 0.8)]
        );

        // A `B-` of the same kind also starts a new span.
        let spans = decoded(&[("B-email", 0.9), ("B-email", 0.8)], &[(0, 5), (5, 10)]);
        assert_eq!(
            spans,
            vec![span("EMAIL", 0, 5, 0.9), span("EMAIL", 5, 10, 0.8)]
        );

        // Zero-length offsets (special tokens) are skipped and end the span.
        let spans = decoded(
            &[("B-email", 0.9), ("I-email", 0.7), ("I-email", 0.6)],
            &[(0, 5), (5, 5), (5, 10)],
        );
        assert_eq!(
            spans,
            vec![span("EMAIL", 0, 5, 0.9), span("EMAIL", 5, 10, 0.6)]
        );
    }

    #[test]
    fn skipped_label_kinds_do_not_poison_later_spans() {
        let spans = decoded(
            &[
                ("B-url", 0.99),
                ("I-url", 0.99),
                ("B-ip_address", 0.99),
                ("I-ip_address", 0.99),
                ("B-private_date", 0.99),
                ("I-private_date", 0.99),
                ("B-email", 0.9),
                ("I-email", 0.9),
            ],
            &[
                (0, 4),
                (4, 8),
                (8, 12),
                (12, 16),
                (16, 20),
                (20, 24),
                (24, 29),
                (29, 34),
            ],
        );
        assert_eq!(spans, vec![span("EMAIL", 24, 34, 0.9)]);

        // An `I-email` directly after an `I-url` must open a new span, not
        // extend the skipped url span.
        let spans = decoded(&[("B-url", 0.99), ("I-email", 0.8)], &[(0, 4), (4, 9)]);
        assert_eq!(spans, vec![span("EMAIL", 4, 9, 0.8)]);
    }

    #[test]
    fn window_merging_unions_same_kind_and_keeps_different_kinds() {
        let merged = merge_spans(vec![span("EMAIL", 5, 15, 0.8), span("EMAIL", 0, 10, 0.9)]);
        assert_eq!(merged, vec![span("EMAIL", 0, 15, 0.9)]);

        let merged = merge_spans(vec![span("PHONE", 0, 10, 0.7), span("EMAIL", 5, 15, 0.8)]);
        assert_eq!(
            merged,
            vec![span("PHONE", 0, 10, 0.7), span("EMAIL", 5, 15, 0.8)]
        );

        let merged = merge_spans(vec![
            span("EMAIL", 3, 7, 0.8),
            span("EMAIL", 3, 7, 0.9),
            span("EMAIL", 3, 7, 0.7),
        ]);
        assert_eq!(merged, vec![span("EMAIL", 3, 7, 0.9)]);
    }

    #[test]
    fn threshold_filtering_respects_boundaries_and_clamps() {
        let spans = vec![
            span("SECRET", 0, 1, 1.0),
            span("EMAIL", 1, 2, 0.8),
            span("PHONE", 2, 3, 0.799),
            span("ACCOUNT", 3, 4, 0.5),
            span("PRIVATE_PERSON", 4, 5, 0.49),
        ];
        assert_eq!(
            threshold_spans(spans.clone(), DEFAULT_MIN_SCORE),
            vec![span("SECRET", 0, 1, 1.0), span("EMAIL", 1, 2, 0.8)]
        );
        assert_eq!(
            threshold_spans(spans.clone(), MIN_SCORE_FLOOR),
            vec![
                span("SECRET", 0, 1, 1.0),
                span("EMAIL", 1, 2, 0.8),
                span("PHONE", 2, 3, 0.799),
                span("ACCOUNT", 3, 4, 0.5),
            ]
        );
        assert_eq!(threshold_spans(spans.clone(), -1.0).len(), 5);
        assert_eq!(threshold_spans(spans, 2.0), vec![span("SECRET", 0, 1, 1.0)]);
        assert_eq!(DEFAULT_MIN_SCORE, 0.8);
        assert_eq!(MIN_SCORE_FLOOR, 0.5);
    }

    #[test]
    fn model_file_sizes_and_digests_are_verified() {
        assert_eq!(
            MODEL_FILES.iter().map(|file| file.bytes).sum::<u64>(),
            TOTAL_MODEL_BYTES
        );
        assert!(MODEL_URL_BASE.contains(MODEL_REVISION));
        assert!(MODEL_URL_BASE.contains(MODEL_NAME));

        let directory = tempfile::tempdir().expect("temp directory");
        let path = directory.path().join("sample.bin");
        fs::write(&path, b"astrlink").expect("write sample");
        assert!(file_size_matches(&path, 8));
        assert!(!file_size_matches(&path, 7));
        assert!(!file_size_matches(&directory.path().join("missing.bin"), 8));

        let mut hasher = Sha256::new();
        hasher.update(fs::read(&path).expect("read sample"));
        let expected = hex::encode(Sha256::digest(b"astrlink"));
        assert!(sha256_matches(hasher, &expected));
        let mut hasher = Sha256::new();
        hasher.update(b"astrlink");
        assert!(!sha256_matches(hasher, &"0".repeat(64)));
    }

    #[test]
    fn status_tracks_model_file_sizes_and_runtime_presence() {
        let directory = tempfile::tempdir().expect("temp directory");
        let store = PrivacyModelStore::new(directory.path());
        assert_eq!(store.status().state, PrivacyModelState::Absent);

        let model_dir = directory.path().join(MODEL_NAME);
        fs::create_dir_all(&model_dir).expect("model directory");
        for file in &MODEL_FILES {
            write_sized_file(&model_dir.join(file.name), file.bytes);
        }
        let status = store.status();
        // A missing managed runtime must not be reported as Ready.
        if status.runtime_available {
            assert_eq!(status.state, PrivacyModelState::Ready);
        } else {
            assert_eq!(status.state, PrivacyModelState::RuntimeMissing);
        }
        assert!(status.downloaded_bytes >= TOTAL_MODEL_BYTES);
        assert!(status.total_bytes >= TOTAL_MODEL_BYTES);
        assert_eq!(status.model, MODEL_NAME);
        assert_eq!(status.revision, MODEL_REVISION);

        fs::remove_file(model_dir.join(MODEL_FILES[0].name)).expect("remove model file");
        assert_eq!(store.status().state, PrivacyModelState::Absent);
    }

    #[test]
    fn scan_without_model_files_reports_not_downloaded() {
        let directory = tempfile::tempdir().expect("temp directory");
        let store = PrivacyModelStore::new(directory.path());
        assert_eq!(
            store.scan_with_budget("hello", DEFAULT_MIN_SCORE, DEFAULT_SCAN_BUDGET),
            Err(PrivacyModelError::NotDownloaded)
        );
        assert_eq!(
            store.scan_with_budget("hello", DEFAULT_MIN_SCORE, Duration::from_millis(1)),
            Err(PrivacyModelError::NotDownloaded)
        );
    }

    fn store_with_model_files(directory: &Path) -> PrivacyModelStore {
        let store = PrivacyModelStore::new(directory);
        let model_dir = directory.join(MODEL_NAME);
        fs::create_dir_all(&model_dir).expect("model directory");
        for file in &MODEL_FILES {
            write_sized_file(&model_dir.join(file.name), file.bytes);
        }
        store
    }

    #[test]
    fn full_model_worker_queue_reports_busy_scans_instead_of_blocking() {
        reset_scan_pressure_for_tests();
        let directory = tempfile::tempdir().expect("temp directory");
        let store = store_with_model_files(directory.path());

        // Fill a one-slot queue and keep the receiver alive so `try_send`
        // reports `Full`, exercising the bounded-backpressure path without
        // spawning the real worker.
        let (sender, receiver) = mpsc::sync_channel(1);
        let (reply, _response) = mpsc::channel();
        sender
            .send(Job {
                text: "already queued".to_string(),
                min_score: DEFAULT_MIN_SCORE,
                budget: Duration::from_millis(1),
                reply,
            })
            .expect("fill the queue");
        *store.inner.jobs.lock().unwrap() = Some(sender);

        let scans = store
            .scan_batch_with_budget(&["first", "second"], DEFAULT_MIN_SCORE, DEFAULT_SCAN_BUDGET)
            .expect("a full queue must not fail the scan");
        assert_eq!(scans.len(), 2);
        assert!(scans
            .iter()
            .all(|scan| scan.timed_out && scan.spans.is_empty() && !scan.truncated));

        reset_scan_pressure_for_tests();
        drop(receiver);
    }

    #[test]
    fn disconnected_model_worker_queue_reports_a_broken_scan() {
        let directory = tempfile::tempdir().expect("temp directory");
        let store = store_with_model_files(directory.path());
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        *store.inner.jobs.lock().unwrap() = Some(sender);

        assert!(matches!(
            store.scan_batch_with_budget(&["first"], DEFAULT_MIN_SCORE, DEFAULT_SCAN_BUDGET),
            Err(PrivacyModelError::Inference(_))
        ));
        assert!(
            store.inner.jobs.lock().unwrap().is_none(),
            "a dead worker must be reset so the next scan can respawn it"
        );
    }

    #[test]
    fn status_json_is_camel_case_with_lowercase_states() {
        let status = PrivacyModelStatus {
            model: MODEL_NAME.to_string(),
            revision: MODEL_REVISION.to_string(),
            state: PrivacyModelState::Downloading,
            downloaded_bytes: 7,
            total_bytes: TOTAL_MODEL_BYTES,
            error: None,
            runtime_available: false,
            runtime_download_supported: true,
        };
        let value = serde_json::to_value(&status).expect("serialize status");
        assert_eq!(value["state"], "downloading");
        assert_eq!(value["downloadedBytes"], 7_u64);
        assert_eq!(value["totalBytes"], TOTAL_MODEL_BYTES);
        assert_eq!(value["runtimeAvailable"], false);
        assert_eq!(value["runtimeDownloadSupported"], true);
        assert!(value.get("downloaded_bytes").is_none());

        for (state, expected) in [
            (PrivacyModelState::Absent, "absent"),
            (PrivacyModelState::Downloading, "downloading"),
            (PrivacyModelState::RuntimeMissing, "runtime_missing"),
            (PrivacyModelState::Ready, "ready"),
            (PrivacyModelState::Error, "error"),
        ] {
            assert_eq!(
                serde_json::to_value(state).expect("serialize state"),
                expected
            );
        }
    }

    #[test]
    fn model_labels_map_to_the_shared_privacy_kinds() {
        // AstrLink Guard's raw labels.
        assert_eq!(mapped_kind("private_person"), Some("PRIVATE_PERSON"));
        assert_eq!(mapped_kind("private_address"), Some("PRIVATE_ADDRESS"));
        assert_eq!(mapped_kind("phone"), Some("PHONE"));
        assert_eq!(mapped_kind("email"), Some("EMAIL"));
        assert_eq!(mapped_kind("account"), Some("ACCOUNT"));
        assert_eq!(mapped_kind("payment_card"), Some("ACCOUNT"));
        assert_eq!(mapped_kind("common_secret"), Some("SECRET"));
        // Magpie's canonical labels, as plugin `pf-serve` detectors emit them.
        assert_eq!(mapped_kind("private_phone"), Some("PHONE"));
        assert_eq!(mapped_kind("private_email"), Some("EMAIL"));
        assert_eq!(mapped_kind("account_number"), Some("ACCOUNT"));
        assert_eq!(mapped_kind("secret"), Some("SECRET"));
        assert_eq!(mapped_kind("url"), None);
        assert_eq!(mapped_kind("ip_address"), None);
        assert_eq!(mapped_kind("private_date"), None);

        let spans = decoded(
            &[
                ("B-url", 0.99),
                ("B-ip_address", 0.99),
                ("B-private_date", 0.99),
                ("B-payment_card", 0.9),
                ("B-common_secret", 0.9),
            ],
            &[(0, 3), (3, 6), (6, 9), (9, 14), (14, 20)],
        );
        assert_eq!(
            spans,
            vec![span("ACCOUNT", 9, 14, 0.9), span("SECRET", 14, 20, 0.9)]
        );
    }

    #[test]
    #[ignore = "requires downloading real ONNX model"]
    fn real_astrlink_guard_finds_personal_data() {
        let root = std::env::temp_dir().join("aitb-astrlink-guard-test");
        let store = PrivacyModelStore::new(&root);
        tokio::runtime::Runtime::new()
            .expect("tokio runtime")
            .block_on(store.download())
            .expect("download model");

        let text = "请联系张伟，电话 13812345678，邮箱 zhangwei@example.com，收货地址：北京市海淀区中关村大街 27 号。";
        let scan = store
            .scan_with_budget(text, DEFAULT_MIN_SCORE, DEFAULT_SCAN_BUDGET)
            .expect("scan personal data");
        assert!(!scan.timed_out);
        assert!(!scan.truncated);
        for found in &scan.spans {
            println!(
                "{} [{:?}] score={:.3}",
                found.kind,
                &text[found.start..found.end],
                found.score
            );
        }
        let contains = |kind: &str, expected: &str| {
            assert!(
                scan.spans.iter().any(|found| {
                    found.kind == kind && text[found.start..found.end].contains(expected)
                }),
                "missing {kind} containing {expected:?}; spans: {:?}",
                scan.spans
            );
        };
        contains("PRIVATE_PERSON", "张伟");
        contains("PHONE", "13812345678");
        contains("EMAIL", "zhangwei@example.com");
        contains("PRIVATE_ADDRESS", "北京市海淀区中关村大街 27 号");
    }
}
