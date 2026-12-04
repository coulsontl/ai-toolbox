//! Optional local privacy model runtime (AstrLink Guard).
//!
//! Model files are downloaded from one pinned revision and verified against the
//! exact sizes and SHA-256 values below. Inference runs on a dedicated worker
//! thread with a bounded time budget; scanned text never leaves the process and
//! errors never carry scanned text or model URLs.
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
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokenizers::Tokenizer;
use tokio::io::AsyncWriteExt as _;

pub(crate) const MODEL_NAME: &str = "astrlink-guard";
pub(crate) const MODEL_REVISION: &str = "7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4";
pub(crate) const DEFAULT_MIN_SCORE: f32 = 0.8;
pub(crate) const MIN_SCORE_FLOOR: f32 = 0.5;
pub(crate) const DEFAULT_SCAN_BUDGET: Duration = Duration::from_secs(2);

const MODEL_URL_BASE: &str =
    "https://huggingface.co/QuantumNous/astrlink-guard/resolve/7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4/int8";

const MODEL_FILE_NAME: &str = "model_int8.onnx";
const MODEL_DATA_FILE_NAME: &str = "model_int8.onnx_data";
const TOKENIZER_FILE_NAME: &str = "tokenizer.json";

const TOTAL_MODEL_BYTES: u64 = 38_958_270;

const MAX_SCAN_TOKENS: usize = 131_072;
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
#[serde(rename_all = "lowercase")]
pub enum PrivacyModelState {
    Absent,
    Downloading,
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
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelSpan {
    /// UTF-8 byte offset into the scanned text.
    pub start: usize,
    pub end: usize,
    pub kind: &'static str,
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
    root: PathBuf,
    /// `std::sync::mpsc::Sender` is `Send` but not `Sync`, so it lives behind a
    /// mutex; the worker thread never holds this `Arc`.
    jobs: Mutex<Sender<Job>>,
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
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let (sender, receiver) = mpsc::channel();
        let worker_root = root.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("privacy-model".into())
            .spawn(move || worker_loop(receiver, worker_root))
        {
            log::warn!("Failed to start the privacy model worker: {error}");
        }
        Self {
            inner: Arc::new(Inner {
                root,
                jobs: Mutex::new(sender),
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
        let state = if downloading {
            PrivacyModelState::Downloading
        } else if error.is_some() {
            PrivacyModelState::Error
        } else if files_ready(&self.inner.root) {
            PrivacyModelState::Ready
        } else {
            PrivacyModelState::Absent
        };
        let downloaded_bytes = if downloading {
            self.inner.progress.load(Ordering::Relaxed)
        } else {
            completed_file_bytes(&self.inner.root)
        };
        PrivacyModelStatus {
            model: MODEL_NAME.to_string(),
            revision: MODEL_REVISION.to_string(),
            state,
            downloaded_bytes,
            total_bytes: TOTAL_MODEL_BYTES,
            error,
            runtime_available: runtime_available(&self.inner.root),
        }
    }

    /// Download the pinned model files if they are missing.
    pub(crate) async fn download(&self) -> Result<(), PrivacyModelError> {
        if self
            .inner
            .downloading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PrivacyModelError::DownloadBusy);
        }
        self.inner
            .progress
            .store(completed_file_bytes(&self.inner.root), Ordering::Relaxed);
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
                self.inner
                    .progress
                    .store(TOTAL_MODEL_BYTES, Ordering::Relaxed);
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
        if !files_ready(&self.inner.root) {
            return Err(PrivacyModelError::NotDownloaded);
        }
        let (reply, response) = mpsc::channel();
        let sender = self
            .inner
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        sender
            .send(Job {
                text: text.to_string(),
                min_score,
                budget,
                reply,
            })
            .map_err(|_| {
                PrivacyModelError::Inference("privacy model worker is unavailable".into())
            })?;
        match response.recv_timeout(budget.saturating_add(REPLY_GRACE)) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(PrivacyModelError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(PrivacyModelError::Inference(
                "privacy model worker stopped".into(),
            )),
        }
    }

    async fn download_files(&self) -> Result<(), PrivacyModelError> {
        let root = self.inner.root.clone();
        fs::create_dir_all(&root).map_err(|error| {
            PrivacyModelError::Download(format!("could not create the model directory: {error}"))
        })?;
        let client = reqwest::Client::new();
        let mut completed = 0_u64;
        for file in &MODEL_FILES {
            let destination = root.join(file.name);
            if file_size_matches(&destination, file.bytes) {
                completed += file.bytes;
                self.inner.progress.store(completed, Ordering::Relaxed);
                continue;
            }
            download_file(&client, &root, file, completed, &self.inner.progress).await?;
            completed += file.bytes;
            self.inner.progress.store(completed, Ordering::Relaxed);
        }
        Ok(())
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

fn worker_loop(receiver: Receiver<Job>, root: PathBuf) {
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
            match ModelRuntime::load(&root) {
                Ok(loaded) => runtime = Some(loaded),
                Err(error) => {
                    let _ = job.reply.send(Err(error));
                    continue;
                }
            }
        }
        let scan = runtime.as_mut().expect("runtime was just loaded").scan(
            &job.text,
            job.min_score,
            job.budget,
        );
        match &scan {
            Ok(_) => consecutive_errors = 0,
            Err(_) => {
                consecutive_errors += 1;
                if consecutive_errors >= MAX_CONSECUTIVE_INFERENCE_ERRORS {
                    runtime = None;
                    consecutive_errors = 0;
                }
            }
        }
        let _ = job.reply.send(scan);
    }
}

struct ModelRuntime {
    tokenizer: Tokenizer,
    session: Session,
    start_token_id: u32,
    end_token_id: u32,
}

impl ModelRuntime {
    fn load(root: &Path) -> Result<Self, PrivacyModelError> {
        let environment = shared_environment(root)?;
        let tokenizer = Tokenizer::from_file(root.join(TOKENIZER_FILE_NAME)).map_err(|error| {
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
            .commit_from_file(root.join(MODEL_FILE_NAME))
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

    fn scan(
        &mut self,
        text: &str,
        min_score: f32,
        budget: Duration,
    ) -> Result<ModelScan, PrivacyModelError> {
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
        let mut timed_out = false;
        for (index, (start, end)) in window_ranges(token_ids.len()).into_iter().enumerate() {
            if index > 0 && started.elapsed() >= budget {
                timed_out = true;
                break;
            }
            raw_spans.extend(self.run_window(&token_ids[start..end], &offsets[start..end])?);
        }
        let spans = raw_spans
            .iter()
            .filter_map(map_raw_span)
            .collect::<Vec<_>>();
        let spans = threshold_spans(merge_spans(spans), min_score);
        Ok(ModelScan {
            spans,
            timed_out,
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
fn shared_environment(root: &Path) -> Result<Environment, PrivacyModelError> {
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    let mut cached = ENVIRONMENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(environment) = cached.as_ref() {
        return Ok(environment.clone());
    }
    let library = runtime_library_path(root)?;
    let environment = ort::init_from(&library)
        .map_err(|error| PrivacyModelError::RuntimeUnavailable(error.to_string()))?
        .build()
        .map_err(|error| PrivacyModelError::RuntimeUnavailable(error.to_string()))?;
    *cached = Some(environment.clone());
    Ok(environment)
}

#[cfg(target_os = "windows")]
fn runtime_available(_root: &Path) -> bool {
    // The official DLL is embedded at compile time.
    true
}

#[cfg(target_os = "macos")]
fn runtime_available(root: &Path) -> bool {
    root.join("runtime").join("libonnxruntime.dylib").is_file()
}

#[cfg(target_os = "linux")]
fn runtime_available(root: &Path) -> bool {
    root.join("runtime").join("libonnxruntime.so").is_file()
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn runtime_available(_root: &Path) -> bool {
    false
}

#[cfg(target_os = "windows")]
fn runtime_library_path(root: &Path) -> Result<PathBuf, PrivacyModelError> {
    const ONNX_RUNTIME_DLL: &[u8] =
        include_bytes!("../../../../resources/onnxruntime/onnxruntime.dll");
    let directory = root.join("runtime");
    fs::create_dir_all(&directory).map_err(|error| {
        PrivacyModelError::RuntimeUnavailable(format!(
            "could not create the runtime directory: {error}"
        ))
    })?;
    let path = directory.join("onnxruntime.dll");
    if !file_size_matches(&path, ONNX_RUNTIME_DLL.len() as u64) {
        let part = directory.join("onnxruntime.dll.part");
        let written = (|| -> std::io::Result<()> {
            use std::io::Write as _;
            let mut file = std::fs::File::create(&part)?;
            file.write_all(ONNX_RUNTIME_DLL)?;
            file.sync_all()
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&part);
            return Err(PrivacyModelError::RuntimeUnavailable(format!(
                "could not write the bundled ONNX Runtime: {error}"
            )));
        }
        if path.exists() {
            fs::remove_file(&path).map_err(|error| {
                PrivacyModelError::RuntimeUnavailable(format!(
                    "could not replace the extracted ONNX Runtime: {error}"
                ))
            })?;
        }
        fs::rename(&part, &path).map_err(|error| {
            PrivacyModelError::RuntimeUnavailable(format!(
                "could not finalize the extracted ONNX Runtime: {error}"
            ))
        })?;
    }
    absolute_path(path)
}

#[cfg(target_os = "macos")]
fn runtime_library_path(root: &Path) -> Result<PathBuf, PrivacyModelError> {
    runtime_library_or_unavailable(
        root.join("runtime").join("libonnxruntime.dylib"),
        "libonnxruntime.dylib",
    )
}

#[cfg(target_os = "linux")]
fn runtime_library_path(root: &Path) -> Result<PathBuf, PrivacyModelError> {
    runtime_library_or_unavailable(
        root.join("runtime").join("libonnxruntime.so"),
        "libonnxruntime.so",
    )
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn runtime_library_or_unavailable(path: PathBuf, name: &str) -> Result<PathBuf, PrivacyModelError> {
    if path.is_file() {
        absolute_path(path)
    } else {
        Err(PrivacyModelError::RuntimeUnavailable(format!(
            "{name} is missing from the privacy model runtime directory"
        )))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn runtime_library_path(_root: &Path) -> Result<PathBuf, PrivacyModelError> {
    Err(PrivacyModelError::RuntimeUnavailable(
        "this platform has no bundled ONNX Runtime".into(),
    ))
}

fn absolute_path(path: PathBuf) -> Result<PathBuf, PrivacyModelError> {
    if path.is_absolute() {
        return Ok(path);
    }
    let directory = std::env::current_dir().map_err(|error| {
        PrivacyModelError::RuntimeUnavailable(format!(
            "could not resolve the ONNX Runtime path: {error}"
        ))
    })?;
    Ok(directory.join(path))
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
        kind,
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
            kind,
            score,
        }
    }

    fn write_sized_file(path: &Path, size: u64) {
        let file = File::create(path).expect("create file");
        file.set_len(size).expect("set length");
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
    fn status_tracks_model_file_sizes() {
        let directory = tempfile::tempdir().expect("temp directory");
        let store = PrivacyModelStore::new(directory.path());
        assert_eq!(store.status().state, PrivacyModelState::Absent);

        for file in &MODEL_FILES {
            write_sized_file(&directory.path().join(file.name), file.bytes);
        }
        let status = store.status();
        assert_eq!(status.state, PrivacyModelState::Ready);
        assert_eq!(status.downloaded_bytes, TOTAL_MODEL_BYTES);
        assert_eq!(status.total_bytes, TOTAL_MODEL_BYTES);
        assert_eq!(status.model, MODEL_NAME);
        assert_eq!(status.revision, MODEL_REVISION);

        fs::remove_file(directory.path().join(MODEL_FILES[0].name)).expect("remove model file");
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
        };
        let value = serde_json::to_value(&status).expect("serialize status");
        assert_eq!(value["state"], "downloading");
        assert_eq!(value["downloadedBytes"], 7_u64);
        assert_eq!(value["totalBytes"], TOTAL_MODEL_BYTES);
        assert_eq!(value["runtimeAvailable"], false);
        assert!(value.get("downloaded_bytes").is_none());

        for (state, expected) in [
            (PrivacyModelState::Absent, "absent"),
            (PrivacyModelState::Downloading, "downloading"),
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
    #[ignore]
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
