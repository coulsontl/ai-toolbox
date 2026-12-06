//! On-demand ONNX Runtime dynamic library.
//!
//! The runtime is no longer bundled into the application binary. The official
//! Microsoft PyPI wheels are plain ZIP archives; the platform-specific library
//! is extracted once into `<privacy_models_dir>/runtime/` and verified with a
//! sibling `.sha256` marker that records the pinned wheel digest.
//!
//! Resolution order:
//! 1. `AI_TOOLBOX_ONNXRUNTIME_PATH`, when it points at a file;
//! 2. the managed copy under `<privacy_models_dir>/runtime/<library>` when its
//!    `.sha256` marker matches the pinned wheel digest.
//!
//! `ort::init_from` must receive this absolute path. `ort::init()` is never
//! used because it can pick up an incompatible library from `PATH`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;

use super::models::PrivacyModelError;

pub(crate) const ENV_RUNTIME_PATH: &str = "AI_TOOLBOX_ONNXRUNTIME_PATH";
pub(crate) const RUNTIME_DIR: &str = "runtime";
const CONNECT_TIMEOUT_SECS: u64 = 30;
const DOWNLOAD_TIMEOUT_SECS: u64 = 600;
const MAX_LIBRARY_BYTES: u64 = 512 * 1024 * 1024;

struct RuntimeSpec {
    url: &'static str,
    archive_bytes: u64,
    archive_sha256: &'static str,
    zip_entry: &'static str,
    target_name: &'static str,
}

const WINDOWS_X86_64: RuntimeSpec = RuntimeSpec {
    url: "https://files.pythonhosted.org/packages/be/ed/b12cea136ccd7b03d924f46b8393faf7ceac21115c0c50e729faa248cf23/onnxruntime-1.31.0-cp312-cp312-win_amd64.whl",
    archive_bytes: 14_888_841,
    archive_sha256: "09d56445c1753e66e0912de69d3f0184016ad9a191dcd6925bf5dd570d2bfbe5",
    zip_entry: "onnxruntime/capi/onnxruntime.dll",
    target_name: "onnxruntime.dll",
};

const WINDOWS_AARCH64: RuntimeSpec = RuntimeSpec {
    url: "https://files.pythonhosted.org/packages/02/ad/37bbc51dcb5cd105c5b2fe98f122b23e90171c2719516964edc65bb1d4cc/onnxruntime-1.31.0-cp312-cp312-win_arm64.whl",
    archive_bytes: 14_740_604,
    archive_sha256: "5c54a0eb7b2b4eef3eb9dcfaf82f5ce880db07288dc309574f6657e9da5cc754",
    zip_entry: "onnxruntime/capi/onnxruntime.dll",
    target_name: "onnxruntime.dll",
};

const MACOS_AARCH64: RuntimeSpec = RuntimeSpec {
    url: "https://files.pythonhosted.org/packages/b3/bd/2ac094311163b803e3626c3937461d6900934bd56cca7601f6150ff860c3/onnxruntime-1.31.0-cp312-cp312-macosx_14_0_arm64.whl",
    archive_bytes: 20_882_054,
    archive_sha256: "aaab9b3af536b06ca27ab5e35e3d429c97457ce76cf298af103f687e8b9975c0",
    zip_entry: "onnxruntime/capi/libonnxruntime.1.31.0.dylib",
    target_name: "libonnxruntime.dylib",
};

const LINUX_X86_64: RuntimeSpec = RuntimeSpec {
    url: "https://files.pythonhosted.org/packages/6c/44/1e9e762b95b7da0a8424913a1ed7c38cdaf88624a3c41ddba24ebac88bc9/onnxruntime-1.31.0-cp312-cp312-manylinux_2_28_x86_64.whl",
    archive_bytes: 23_760_984,
    archive_sha256: "5e129d6c56abd53e659cb70f00a108d6824086470ff99c2e47a82e5786563db3",
    zip_entry: "onnxruntime/capi/libonnxruntime.so.1.31.0",
    target_name: "libonnxruntime.so",
};

const LINUX_AARCH64: RuntimeSpec = RuntimeSpec {
    url: "https://files.pythonhosted.org/packages/53/1a/561b43ca1536d9e81d1785bb8a1a260a9e314ef6d04976ba0411c652bda1/onnxruntime-1.31.0-cp312-cp312-manylinux_2_28_aarch64.whl",
    archive_bytes: 21_420_804,
    archive_sha256: "35758d7606d578ec5b9d65f6e8a1f488013194c3f6097038a3223cb26d35ef9a",
    zip_entry: "onnxruntime/capi/libonnxruntime.so.1.31.0",
    target_name: "libonnxruntime.so",
};

fn current_spec() -> Option<&'static RuntimeSpec> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some(&WINDOWS_X86_64),
        ("windows", "aarch64") => Some(&WINDOWS_AARCH64),
        ("macos", "aarch64") => Some(&MACOS_AARCH64),
        ("linux", "x86_64") => Some(&LINUX_X86_64),
        ("linux", "aarch64") => Some(&LINUX_AARCH64),
        _ => None,
    }
}

fn runtime_dir(root: &Path) -> PathBuf {
    root.join(RUNTIME_DIR)
}

fn managed_library_path(root: &Path, spec: &RuntimeSpec) -> PathBuf {
    runtime_dir(root).join(spec.target_name)
}

fn marker_path(root: &Path, spec: &RuntimeSpec) -> PathBuf {
    runtime_dir(root).join(format!("{}.sha256", spec.target_name))
}

/// Whether the pinned wheel has already been extracted into the managed
/// directory with a matching digest marker.
fn managed_runtime_valid(root: &Path, spec: &RuntimeSpec) -> bool {
    let library = managed_library_path(root, spec);
    let marker = marker_path(root, spec);
    if !library.is_file() {
        return false;
    }
    fs::read_to_string(marker)
        .map(|value| value.trim() == spec.archive_sha256)
        .unwrap_or(false)
}

fn env_runtime_path() -> Option<PathBuf> {
    let raw = std::env::var_os(ENV_RUNTIME_PATH)?;
    let path = PathBuf::from(raw);
    path.is_file().then(|| absolute_path(path))
}

fn manual_fallback_library_path(root: &Path) -> PathBuf {
    let name = match std::env::consts::OS {
        "windows" => "onnxruntime.dll",
        "macos" => "libonnxruntime.dylib",
        _ => "libonnxruntime.so",
    };
    runtime_dir(root).join(name)
}

/// Absolute path of the ONNX Runtime library this process must load.
pub(crate) fn runtime_library_path(root: &Path) -> Result<PathBuf, PrivacyModelError> {
    if let Some(path) = env_runtime_path() {
        return Ok(path);
    }
    let Some(spec) = current_spec() else {
        let manual = manual_fallback_library_path(root);
        if manual.is_file() {
            return Ok(absolute_path(manual));
        }
        return Err(PrivacyModelError::RuntimeUnavailable(format!(
            "no managed ONNX Runtime is available for {}/{}; set {ENV_RUNTIME_PATH} or place {} under {RUNTIME_DIR}/",
            std::env::consts::OS,
            std::env::consts::ARCH,
            manual
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("the ONNX Runtime library")
        )));
    };
    if managed_runtime_valid(root, spec) {
        return Ok(absolute_path(managed_library_path(root, spec)));
    }
    Err(PrivacyModelError::RuntimeUnavailable(format!(
        "{} is missing from the privacy model runtime directory",
        spec.target_name
    )))
}

pub(crate) fn runtime_available(root: &Path) -> bool {
    runtime_library_path(root).is_ok()
}

/// Whether this platform has a pinned managed runtime download at all.
pub(crate) fn runtime_download_supported() -> bool {
    current_spec().is_some()
}

/// True when a managed download would add the runtime to the download plan.
fn managed_download_needed(root: &Path) -> bool {
    if env_runtime_path().is_some() {
        return false;
    }
    match current_spec() {
        Some(spec) => !managed_runtime_valid(root, spec),
        None => false,
    }
}

/// Bytes the runtime contributes to the model download progress, both for the
/// expected total and for the already-completed part.
pub(crate) fn runtime_archive_total(_root: &Path) -> u64 {
    if env_runtime_path().is_some() {
        return 0;
    }
    match current_spec() {
        Some(spec) => spec.archive_bytes,
        None => 0,
    }
}

pub(crate) fn runtime_archive_completed(root: &Path) -> u64 {
    if env_runtime_path().is_some() {
        return 0;
    }
    match current_spec() {
        Some(spec) if managed_runtime_valid(root, spec) => spec.archive_bytes,
        _ => 0,
    }
}

/// Download and extract the pinned wheel when the managed runtime is missing.
/// Returns the wheel byte count added to the progress total (0 when no runtime
/// work was needed).
pub(crate) async fn ensure_downloaded(
    root: &Path,
    db: Option<&crate::db::SqliteDbState>,
    progress: &AtomicU64,
    completed: u64,
) -> Result<u64, PrivacyModelError> {
    if !managed_download_needed(root) {
        return Ok(0);
    }
    let spec = current_spec().ok_or_else(|| {
        PrivacyModelError::RuntimeUnavailable("this platform has no managed ONNX Runtime".into())
    })?;
    let directory = runtime_dir(root);
    fs::create_dir_all(&directory).map_err(|error| {
        PrivacyModelError::Download(format!(
            "could not create the ONNX Runtime directory: {error}"
        ))
    })?;
    let client = download_client(db).await?;
    let archive = directory.join(format!("{}.whl.part", spec.target_name));
    let result = download_archive(&client, spec, &archive, progress, completed).await;
    if result.is_err() {
        let _ = fs::remove_file(&archive);
    }
    result?;
    let extracted = extract_entry(spec, &archive, root);
    let _ = fs::remove_file(&archive);
    extracted?;
    Ok(spec.archive_bytes)
}

async fn download_client(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<reqwest::Client, PrivacyModelError> {
    match db {
        Some(db) => crate::http_client::client_with_connect_and_total_timeout(
            db,
            CONNECT_TIMEOUT_SECS,
            DOWNLOAD_TIMEOUT_SECS,
        )
        .await
        .map_err(PrivacyModelError::Download),
        None => crate::http_client::create_client_with_env_proxy_and_connect_timeout(
            CONNECT_TIMEOUT_SECS,
            DOWNLOAD_TIMEOUT_SECS,
        )
        .map_err(PrivacyModelError::Download),
    }
}

async fn download_archive(
    client: &reqwest::Client,
    spec: &RuntimeSpec,
    part: &Path,
    progress: &AtomicU64,
    completed: u64,
) -> Result<(), PrivacyModelError> {
    let mut response = client
        .get(spec.url)
        .send()
        .await
        .map_err(download_request_error)?;
    if !response.status().is_success() {
        return Err(PrivacyModelError::Download(format!(
            "HTTP {} while fetching the ONNX Runtime wheel",
            response.status().as_u16()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > spec.archive_bytes)
    {
        return Err(PrivacyModelError::Download(
            "the ONNX Runtime wheel is larger than expected".into(),
        ));
    }
    let mut output = tokio::fs::File::create(part).await.map_err(|error| {
        PrivacyModelError::Download(format!(
            "could not create the ONNX Runtime wheel file: {error}"
        ))
    })?;
    let mut hasher = Sha256::new();
    let mut written = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(download_request_error)? {
        written += chunk.len() as u64;
        if written > spec.archive_bytes {
            return Err(PrivacyModelError::Download(
                "the ONNX Runtime wheel is larger than expected".into(),
            ));
        }
        hasher.update(&chunk);
        output.write_all(&chunk).await.map_err(|error| {
            PrivacyModelError::Download(format!("could not write the ONNX Runtime wheel: {error}"))
        })?;
        progress.store(completed + written, Ordering::Relaxed);
    }
    output.sync_all().await.map_err(|error| {
        PrivacyModelError::Download(format!("could not flush the ONNX Runtime wheel: {error}"))
    })?;
    drop(output);
    if written != spec.archive_bytes {
        return Err(PrivacyModelError::Download(
            "the ONNX Runtime wheel has an unexpected size".into(),
        ));
    }
    if hex::encode(hasher.finalize()) != spec.archive_sha256 {
        return Err(PrivacyModelError::Download(
            "the ONNX Runtime wheel failed SHA-256 verification".into(),
        ));
    }
    Ok(())
}

fn download_request_error(error: reqwest::Error) -> PrivacyModelError {
    // Never surface the download URL or its query.
    PrivacyModelError::Download(error.without_url().to_string())
}

fn extract_entry(spec: &RuntimeSpec, archive: &Path, root: &Path) -> Result<(), PrivacyModelError> {
    let directory = runtime_dir(root);
    let library = managed_library_path(root, spec);
    let part = directory.join(format!("{}.part", spec.target_name));
    let result = (|| -> Result<(), PrivacyModelError> {
        fs::create_dir_all(&directory).map_err(|error| {
            PrivacyModelError::Download(format!(
                "could not create the ONNX Runtime directory: {error}"
            ))
        })?;
        let file = fs::File::open(archive).map_err(|error| {
            PrivacyModelError::Download(format!("could not open the ONNX Runtime wheel: {error}"))
        })?;
        let mut zip = zip::ZipArchive::new(file).map_err(|error| {
            PrivacyModelError::Download(format!("could not read the ONNX Runtime wheel: {error}"))
        })?;
        let mut entry = zip.by_name(spec.zip_entry).map_err(|_| {
            PrivacyModelError::Download(
                "the ONNX Runtime wheel does not contain the expected library".into(),
            )
        })?;
        if entry.size() == 0 || entry.size() > MAX_LIBRARY_BYTES {
            return Err(PrivacyModelError::Download(
                "the ONNX Runtime library has an unexpected size".into(),
            ));
        }
        let mut output = fs::File::create(&part).map_err(|error| {
            PrivacyModelError::Download(format!(
                "could not create the ONNX Runtime library: {error}"
            ))
        })?;
        let mut buffer = [0_u8; 64 * 1024];
        let mut written = 0_u64;
        loop {
            let read = entry.read(&mut buffer).map_err(|error| {
                PrivacyModelError::Download(format!(
                    "could not extract the ONNX Runtime library: {error}"
                ))
            })?;
            if read == 0 {
                break;
            }
            written += read as u64;
            if written > MAX_LIBRARY_BYTES {
                return Err(PrivacyModelError::Download(
                    "the ONNX Runtime library has an unexpected size".into(),
                ));
            }
            output.write_all(&buffer[..read]).map_err(|error| {
                PrivacyModelError::Download(format!(
                    "could not write the ONNX Runtime library: {error}"
                ))
            })?;
        }
        output.sync_all().map_err(|error| {
            PrivacyModelError::Download(format!(
                "could not flush the ONNX Runtime library: {error}"
            ))
        })?;
        drop(output);
        if written == 0 {
            return Err(PrivacyModelError::Download(
                "the ONNX Runtime library is empty".into(),
            ));
        }
        let _ = fs::remove_file(&library);
        fs::rename(&part, &library).map_err(|error| {
            PrivacyModelError::Download(format!(
                "could not finalize the ONNX Runtime library: {error}"
            ))
        })?;
        write_marker(root, spec)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

fn write_marker(root: &Path, spec: &RuntimeSpec) -> Result<(), PrivacyModelError> {
    let marker = marker_path(root, spec);
    let temp = marker.with_extension("sha256.part");
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(format!("{}\n", spec.archive_sha256).as_bytes())?;
        file.sync_all()
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(PrivacyModelError::Download(format!(
            "could not write the ONNX Runtime checksum: {error}"
        )));
    }
    let _ = fs::remove_file(&marker);
    fs::rename(&temp, &marker).map_err(|error| {
        PrivacyModelError::Download(format!(
            "could not finalize the ONNX Runtime checksum: {error}"
        ))
    })
}

fn absolute_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return path;
    }
    std::env::current_dir()
        .map(|directory| directory.join(&path))
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_specs_are_pinned_and_consistent() {
        for spec in [
            &WINDOWS_X86_64,
            &WINDOWS_AARCH64,
            &MACOS_AARCH64,
            &LINUX_X86_64,
            &LINUX_AARCH64,
        ] {
            assert!(spec
                .url
                .starts_with("https://files.pythonhosted.org/packages/"));
            assert!(spec.url.contains("onnxruntime-1.31.0-cp312-cp312-"));
            assert_eq!(spec.archive_sha256.len(), 64);
            assert!(spec.zip_entry.starts_with("onnxruntime/capi/"));
            assert!(spec.archive_bytes > 0);
            assert!(!spec.target_name.is_empty());
        }
    }

    #[test]
    fn managed_runtime_requires_a_matching_marker() {
        let directory = tempfile::tempdir().expect("temp directory");
        let spec = &LINUX_X86_64;
        let runtime = runtime_dir(directory.path());
        fs::create_dir_all(&runtime).expect("runtime directory");
        fs::write(managed_library_path(directory.path(), spec), b"lib").expect("library");
        assert!(!managed_runtime_valid(directory.path(), spec));

        fs::write(marker_path(directory.path(), spec), "deadbeef").expect("bad marker");
        assert!(!managed_runtime_valid(directory.path(), spec));

        fs::write(marker_path(directory.path(), spec), spec.archive_sha256).expect("marker");
        assert!(managed_runtime_valid(directory.path(), spec));
    }

    #[test]
    fn extraction_writes_the_library_and_digest_marker() {
        let directory = tempfile::tempdir().expect("temp directory");
        let archive = directory.path().join("runtime.whl");
        {
            let file = fs::File::create(&archive).expect("archive");
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("onnxruntime/capi/libonnxruntime.so.1.31.0", options)
                .expect("start entry");
            zip.write_all(b"fake onnx runtime").expect("entry body");
            zip.finish().expect("finish zip");
        }
        let spec = &LINUX_X86_64;
        extract_entry(spec, &archive, directory.path()).expect("extract");
        assert_eq!(
            fs::read(managed_library_path(directory.path(), spec)).expect("library"),
            b"fake onnx runtime"
        );
        assert!(managed_runtime_valid(directory.path(), spec));
        assert!(!directory
            .path()
            .join(RUNTIME_DIR)
            .join("libonnxruntime.so.part")
            .exists());
    }
}
