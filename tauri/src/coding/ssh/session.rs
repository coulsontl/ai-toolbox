//! SSH 持久连接会话管理（基于 russh 库）
//!
//! 维护一个进程内持久 SSH 连接，所有操作复用该连接。
//! 网络断开后自动重连。跨平台兼容（Windows/macOS/Linux）。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use log::{info, warn};
use russh::keys::ssh_key;
use russh::{client, ChannelMsg, Disconnect};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use super::key_file;
use super::types::SSHConnection;

/// 加载私钥：优先从内容直接解析，否则从文件路径加载
fn load_private_key(conn: &SSHConnection) -> Result<russh::keys::PrivateKey, String> {
    let passphrase = if conn.passphrase.is_empty() {
        None
    } else {
        Some(conn.passphrase.as_str())
    };

    let content = conn.private_key_content.trim();
    if !content.is_empty() && key_file::is_private_key_content(content) {
        // 直接从内存解析私钥，不写入文件
        russh::keys::decode_secret_key(content, passphrase)
            .map_err(|e| format!("解析私钥内容失败: {}", e))
    } else if !conn.private_key_path.is_empty() {
        let expanded = crate::coding::expand_local_path(&conn.private_key_path)?;
        russh::keys::load_secret_key(&expanded, passphrase)
            .map_err(|e| format!("加载私钥文件失败: {}", e))
    } else {
        Err("未提供私钥路径或私钥内容".to_string())
    }
}

/// The shell dialect that receives `exec` requests on the remote host.
///
/// Only a POSIX shell can run the sync commands this module builds today
/// (`mkdir -p`, `mv`, `rm -rf`, `$HOME`, the skills target script). Windows
/// OpenSSH defaults to `cmd.exe` or PowerShell, which fail those commands and
/// report the failure in the console code page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteShellKind {
    Posix,
    WindowsCmd,
    WindowsPowerShell,
    Unknown,
}

impl RemoteShellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Posix => "posix",
            Self::WindowsCmd => "windows_cmd",
            Self::WindowsPowerShell => "windows_powershell",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_posix(self) -> bool {
        matches!(self, Self::Posix)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Posix => "POSIX shell",
            Self::WindowsCmd => "Windows cmd.exe",
            Self::WindowsPowerShell => "Windows PowerShell",
            Self::Unknown => "unknown shell",
        }
    }
}

/// Raw command result. Non-zero exits are not errors here so callers can probe
/// the remote shell without turning expected failures into transport errors.
struct CommandOutput {
    stdout: String,
    stderr: String,
    exit_code: Option<u32>,
}

impl CommandOutput {
    fn succeeded(&self) -> bool {
        matches!(self.exit_code, Some(0) | None)
    }
}

const POSIX_SHELL_PROBE: &str = "[ 1 -eq 1 ] && echo __AI_TOOLBOX_POSIX_SHELL__";
const POWERSHELL_PROBE: &str = "$PSVersionTable.PSVersion.ToString()";
const CMD_PROBE: &str = "cmd /c ver";

/// macOS `EHOSTUNREACH` errno value returned by NECP when Local Network Privacy blocks a LAN socket.
const MACOS_EHOSTUNREACH: i32 = 65;

const HEALTH_CHECK_BASE_SECS: u64 = 60;
const HEALTH_CHECK_MAX_SECS: u64 = 600;

/// Compute the wait interval before the next background SSH health check.
///
/// Uses 60s when healthy, and backs off exponentially up to 10 minutes on
/// consecutive reconnect failures so persistent blocks (e.g. macOS Local Network
/// Privacy or an offline LAN host) do not spam reconnect logs every minute.
pub fn next_health_check_delay(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.min(4);
    let secs = HEALTH_CHECK_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(HEALTH_CHECK_MAX_SECS);
    Duration::from_secs(secs)
}

fn format_connect_error(host: &str, port: u16, error: &russh::Error) -> String {
    format_connect_error_for_platform(host, port, error, cfg!(target_os = "macos"))
}

fn format_connect_error_for_platform(
    host: &str,
    port: u16,
    error: &russh::Error,
    is_macos: bool,
) -> String {
    let is_local_network_block = is_macos
        && matches!(
            error,
            russh::Error::IO(io_err)
                if io_err.raw_os_error() == Some(MACOS_EHOSTUNREACH)
                    || io_err.kind() == std::io::ErrorKind::HostUnreachable
        );

    if is_local_network_block {
        format!(
            "连接到 {}:{} 失败（可能被 macOS 本地网络权限拦截）: {}",
            host, port, error
        )
    } else {
        format!("连接到 {}:{} 失败: {}", host, port, error)
    }
}

/// SSH 会话状态
#[derive(Debug, Clone, PartialEq)]
pub enum SessionStatus {
    /// 未连接
    Disconnected,
    /// 连接中
    Connecting,
    /// 已连接
    Connected,
    /// 连接失败
    Failed(String),
}

/// russh 客户端 Handler 实现
struct SshHandler;

impl client::Handler for SshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &ssh_key::PublicKey,
    ) -> Result<bool, Self::Error> {
        // TODO: 实现 known_hosts 验证以达到真正的 StrictHostKeyChecking=accept-new 行为
        // 当前行为等同于 StrictHostKeyChecking=no，无条件接受所有服务器密钥
        Ok(true)
    }
}

/// 对已建立的 SSH 连接进行用户认证（密码、公钥或 none）
async fn authenticate(
    session: &mut client::Handle<SshHandler>,
    conn: &SSHConnection,
) -> Result<(), String> {
    if conn.auth_method == "none" {
        let auth_result = session
            .authenticate_none(&conn.username)
            .await
            .map_err(|e| format!("无认证失败: {}", e))?;
        if !auth_result.success() {
            return Err("无认证失败: 服务器不接受 none 认证".to_string());
        }
    } else if conn.auth_method == "password" && !conn.password.is_empty() {
        let auth_result = session
            .authenticate_password(&conn.username, &conn.password)
            .await
            .map_err(|e| format!("密码认证失败: {}", e))?;
        if !auth_result.success() {
            return Err("密码认证失败: 用户名或密码错误".to_string());
        }
    } else if conn.auth_method == "key" {
        let key_pair = load_private_key(conn)?;

        let auth_result = session
            .authenticate_publickey(
                &conn.username,
                russh::keys::PrivateKeyWithHashAlg::new(
                    Arc::new(key_pair),
                    session
                        .best_supported_rsa_hash()
                        .await
                        .map_err(|e| format!("获取 RSA hash 算法失败: {}", e))?
                        .flatten(),
                ),
            )
            .await
            .map_err(|e| format!("公钥认证失败: {}", e))?;
        if !auth_result.success() {
            return Err("公钥认证失败: 密钥不被服务器接受".to_string());
        }
    } else {
        return Err(format!("不支持的认证方式: {}", conn.auth_method));
    }
    Ok(())
}

/// SSH 持久连接会话管理器
pub struct SshSession {
    /// 当前使用的连接信息
    conn: Option<SSHConnection>,
    /// russh 持久连接句柄
    handle: Option<client::Handle<SshHandler>>,
    /// 当前会话状态
    status: SessionStatus,
    /// 是否正在进行同步操作（防止并发）
    syncing: AtomicBool,
    /// 复用的 SFTP 会话。建立 subsystem 需要额外往返；一次同步里有几十个
    /// 文件和目录映射，复用同一个会话可以省掉重复握手。
    sftp: Mutex<Option<Arc<russh_sftp::client::SftpSession>>>,
}

/// 全局 SSH 会话状态，注册到 Tauri State
pub struct SshSessionState(pub Arc<Mutex<SshSession>>);

impl SshSession {
    /// 创建新会话（不连接）
    pub fn new() -> Self {
        Self {
            conn: None,
            handle: None,
            status: SessionStatus::Disconnected,
            syncing: AtomicBool::new(false),
            sftp: Mutex::new(None),
        }
    }

    /// 获取当前状态
    pub fn status(&self) -> &SessionStatus {
        &self.status
    }

    /// 获取当前连接信息
    pub fn conn(&self) -> Option<&SSHConnection> {
        self.conn.as_ref()
    }

    /// 建立持久连接
    pub async fn connect(&mut self, conn: &SSHConnection) -> Result<(), String> {
        // 如果已连接同一个目标，先检查是否存活
        if self.conn.as_ref().map(|c| &c.id) == Some(&conn.id) && self.is_alive() {
            self.status = SessionStatus::Connected;
            return Ok(());
        }

        // 如果之前连接了不同目标，先断开
        self.disconnect().await;

        self.status = SessionStatus::Connecting;
        self.conn = Some(conn.clone());

        match self.do_connect(conn).await {
            Ok(handle) => {
                self.handle = Some(handle);
                self.status = SessionStatus::Connected;
                info!(
                    "SSH 连接已建立: {}@{}:{}",
                    conn.username, conn.host, conn.port
                );
                Ok(())
            }
            Err(e) => {
                let err = format!("SSH 连接失败: {}", e);
                self.status = SessionStatus::Failed(err.clone());
                Err(err)
            }
        }
    }

    /// 内部连接逻辑
    async fn do_connect(&self, conn: &SSHConnection) -> Result<client::Handle<SshHandler>, String> {
        let config = client::Config {
            inactivity_timeout: Some(Duration::from_secs(90)),
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 3,
            ..Default::default()
        };

        let handler = SshHandler;
        let mut session = tokio::time::timeout(
            Duration::from_secs(30),
            client::connect(Arc::new(config), (conn.host.as_str(), conn.port), handler),
        )
        .await
        .map_err(|_| format!("连接超时: {}:{}", conn.host, conn.port))?
        .map_err(|e| format_connect_error(&conn.host, conn.port, &e))?;

        authenticate(&mut session, conn).await?;

        Ok(session)
    }

    /// 检查连接是否存活
    pub fn is_alive(&self) -> bool {
        match &self.handle {
            Some(handle) => !handle.is_closed(),
            None => false,
        }
    }

    /// 确保连接可用（不可用时自动重连）
    pub async fn ensure_connected(&mut self) -> Result<(), String> {
        if self.is_alive() {
            self.status = SessionStatus::Connected;
            return Ok(());
        }
        let conn = self
            .conn
            .clone()
            .ok_or("没有可用的 SSH 连接配置".to_string())?;
        warn!("SSH 连接已断开，正在重连...");
        self.connect(&conn).await
    }

    /// 断开连接
    pub async fn disconnect(&mut self) {
        *self.sftp.lock().await = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
            if let Some(conn) = &self.conn {
                info!(
                    "SSH 连接已断开: {}@{}:{}",
                    conn.username, conn.host, conn.port
                );
            }
        }
        self.conn = None;
        self.status = SessionStatus::Disconnected;
    }

    /// 在远程执行命令并返回 stdout
    pub async fn exec_command(&self, cmd: &str) -> Result<String, String> {
        let handle = self.handle.as_ref().ok_or("SSH 会话未建立")?;
        let output = exec_capture(handle, cmd).await?;

        if output.succeeded() {
            return Ok(output.stdout);
        }

        let detail = if !output.stderr.trim().is_empty() {
            output.stderr.trim().to_string()
        } else {
            output.stdout.trim().to_string()
        };
        Err(format!(
            "远程命令退出码 {}: {}",
            output.exit_code.unwrap_or(1),
            detail
        ))
    }

    /// Probe which shell receives remote commands.
    pub async fn detect_shell_kind(&self) -> RemoteShellKind {
        match &self.handle {
            Some(handle) => probe_remote_shell(handle).await.0,
            None => RemoteShellKind::Unknown,
        }
    }

    /// 在远程执行命令，带 stdin 输入
    pub async fn exec_command_with_stdin(
        &self,
        cmd: &str,
        stdin_data: &[u8],
    ) -> Result<(), String> {
        let handle = self.handle.as_ref().ok_or("SSH 会话未建立")?;

        let mut channel = handle
            .channel_open_session()
            .await
            .map_err(|e| format!("打开 SSH channel 失败: {}", e))?;

        channel
            .exec(true, cmd)
            .await
            .map_err(|e| format!("执行远程命令失败: {}", e))?;

        channel
            .data(stdin_data)
            .await
            .map_err(|e| format!("写入 stdin 失败: {}", e))?;

        channel
            .eof()
            .await
            .map_err(|e| format!("发送 EOF 失败: {}", e))?;

        let mut stderr_buf = Vec::new();
        let mut exit_code: Option<u32> = None;
        loop {
            let Some(msg) = channel.wait().await else {
                break;
            };
            match msg {
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = Some(exit_status);
                }
                ChannelMsg::ExtendedData { ref data, ext } => {
                    if ext == 1 {
                        stderr_buf.extend_from_slice(data);
                    }
                }
                _ => {}
            }
        }

        match exit_code {
            Some(0) | None => Ok(()),
            Some(code) => {
                let stderr = decode_remote_text(&stderr_buf);
                let detail = if !stderr.trim().is_empty() {
                    format!(": {}", stderr.trim())
                } else {
                    String::new()
                };
                Err(format!("远程命令退出码 {}{}", code, detail))
            }
        }
    }

    /// 创建 SFTP 会话（供需要批量文件操作的调用方复用）
    pub async fn create_sftp_session(&self) -> Result<russh_sftp::client::SftpSession, String> {
        let handle = self.handle.as_ref().ok_or("SSH 会话未建立")?;

        let channel = handle
            .channel_open_session()
            .await
            .map_err(|e| format!("打开 SFTP channel 失败: {}", e))?;

        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| format!("请求 SFTP 子系统失败: {}", e))?;

        russh_sftp::client::SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| format!("初始化 SFTP 会话失败: {}", e))
    }

    /// Return the shared SFTP session, creating it on first use.
    ///
    /// The session is invalidated by [`Self::disconnect`], so a reconnect never
    /// keeps using a subsystem bound to the old SSH connection.
    pub(crate) async fn shared_sftp_session(
        &self,
    ) -> Result<Arc<russh_sftp::client::SftpSession>, String> {
        let cached = { self.sftp.lock().await.as_ref().cloned() };
        if let Some(session) = cached {
            return Ok(session);
        }
        let session = Arc::new(self.create_sftp_session().await?);
        *self.sftp.lock().await = Some(session.clone());
        Ok(session)
    }

    /// Drop the cached SFTP session after an I/O failure. The SSH connection
    /// itself may still be alive while the SFTP subsystem is unusable; without
    /// this, every following sync would keep reusing the broken session.
    pub(crate) async fn invalidate_sftp_session(&self) {
        *self.sftp.lock().await = None;
    }

    /// 通过 SFTP 上传单个文件
    pub async fn upload_file(&self, local_path: &str, remote_path: &str) -> Result<(), String> {
        let sftp = self.shared_sftp_session().await?;
        match upload_file_via_sftp(&sftp, local_path, remote_path).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.invalidate_sftp_session().await;
                Err(error)
            }
        }
    }

    /// 通过 SFTP 递归上传目录
    pub async fn upload_dir(&self, local_path: &str, remote_path: &str) -> Result<(), String> {
        self.upload_dir_with_excludes(local_path, remote_path, &[])
            .await
    }

    /// 通过 SFTP 递归上传目录，并按目录名跳过 excluded folders
    pub async fn upload_dir_with_excludes(
        &self,
        local_path: &str,
        remote_path: &str,
        excluded_names: &[String],
    ) -> Result<(), String> {
        self.upload_dir_with_excludes_and_progress(local_path, remote_path, excluded_names, None)
            .await
    }

    /// 通过 SFTP 递归上传目录，并在每个实际上传文件前报告相对路径
    pub async fn upload_dir_with_excludes_and_progress(
        &self,
        local_path: &str,
        remote_path: &str,
        excluded_names: &[String],
        current_file_reporter: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> Result<(), String> {
        let sftp = self.shared_sftp_session().await?;

        // 将 ~ 展开为绝对路径
        let abs_remote_path = resolve_remote_path(&sftp, remote_path).await?;
        let excluded_names: HashSet<String> = excluded_names.iter().cloned().collect();
        let mut stats = DirectoryUploadStats::default();
        let local_root = std::path::Path::new(local_path);
        let mut files = Vec::new();

        // 第一遍只遍历本地目录并创建远端目录；第二遍并发上传文件。
        if let Err(error) = collect_directory_uploads(
            &sftp,
            local_root,
            local_root,
            &abs_remote_path,
            &excluded_names,
            &mut stats,
            &mut files,
        )
        .await
        {
            self.invalidate_sftp_session().await;
            return Err(error);
        }

        if let Err(error) = upload_collected_files(&sftp, &files, current_file_reporter).await {
            self.invalidate_sftp_session().await;
            return Err(error);
        }

        if stats.skipped_excluded_dirs > 0 {
            info!(
                "SSH directory upload skipped excluded directories: local_path={}, remote_path={}, skipped_count={}, excludes={:?}",
                local_path, remote_path, stats.skipped_excluded_dirs, excluded_names
            );
        }

        Ok(())
    }

    /// 获取 user@host 字符串
    pub fn target_str(&self) -> Result<String, String> {
        let conn = self.conn.as_ref().ok_or("SSH 会话未建立")?;
        Ok(format!("{}@{}", conn.username, conn.host))
    }

    /// 尝试获取同步锁（防止并发同步）
    pub fn try_acquire_sync_lock(&self) -> bool {
        self.syncing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// 释放同步锁
    pub fn release_sync_lock(&self) {
        self.syncing.store(false, Ordering::SeqCst);
    }
}

/// Result of probing a standalone SSH connection before saving/syncing.
pub struct RemoteConnectionProbe {
    pub shell_kind: RemoteShellKind,
    pub server_info: Option<String>,
    pub is_root: Option<bool>,
}

/// 创建一个独立的临时 SSH 连接并探测远端 Shell。
pub async fn probe_connection(conn: &SSHConnection) -> Result<RemoteConnectionProbe, String> {
    let config = client::Config {
        inactivity_timeout: Some(Duration::from_secs(10)),
        ..Default::default()
    };

    let handler = SshHandler;
    let mut session = tokio::time::timeout(
        Duration::from_secs(15),
        client::connect(Arc::new(config), (conn.host.as_str(), conn.port), handler),
    )
    .await
    .map_err(|_| format!("连接超时: {}:{}", conn.host, conn.port))?
    .map_err(|e| format_connect_error(&conn.host, conn.port, &e))?;

    authenticate(&mut session, conn).await?;

    let (shell_kind, server_info) = probe_remote_shell(&session).await;
    let is_root = if shell_kind.is_posix() {
        probe_remote_is_root(&session).await
    } else {
        None
    };
    let _ = session.disconnect(Disconnect::ByApplication, "", "").await;

    Ok(RemoteConnectionProbe {
        shell_kind,
        server_info,
        is_root,
    })
}

/// Parse `id -u` output. Only a pure numeric uid is accepted; anything else is
/// treated as unknown so a broken probe never marks a remote as root.
fn parse_remote_uid(output: &str) -> Option<u32> {
    output.trim().parse::<u32>().ok()
}

async fn probe_remote_is_root(handle: &client::Handle<SshHandler>) -> Option<bool> {
    let output = exec_capture(handle, "id -u").await.ok()?;
    if !output.succeeded() {
        return None;
    }
    parse_remote_uid(&output.stdout).map(|uid| uid == 0)
}

/// Run one command and capture stdout/stderr/exit status.
///
/// Unlike [`SshSession::exec_command`], a non-zero exit status is returned as
/// data instead of an error, so shell probes can try several dialects.
async fn exec_capture(
    handle: &client::Handle<SshHandler>,
    cmd: &str,
) -> Result<CommandOutput, String> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("打开 SSH channel 失败: {}", e))?;

    channel
        .exec(true, cmd)
        .await
        .map_err(|e| format!("执行远程命令失败: {}", e))?;

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let mut exit_code: Option<u32> = None;

    loop {
        let Some(msg) = channel.wait().await else {
            break;
        };
        match msg {
            ChannelMsg::Data { ref data } => {
                stdout_buf.extend_from_slice(data);
            }
            ChannelMsg::ExtendedData { ref data, ext } => {
                if ext == 1 {
                    // SSH_EXTENDED_DATA_STDERR
                    stderr_buf.extend_from_slice(data);
                }
            }
            ChannelMsg::ExitStatus { exit_status } => {
                exit_code = Some(exit_status);
            }
            _ => {}
        }
    }

    // Both streams get the same decoder: a localized Windows banner (`cmd /c
    // ver`) is GBK on the stdout side too, and decoding only stderr left the
    // probe's `server_info` full of replacement characters.
    Ok(CommandOutput {
        stdout: decode_remote_text(&stdout_buf),
        stderr: decode_remote_text(&stderr_buf),
        exit_code,
    })
}

/// Identify which shell dialect receives `exec` requests.
async fn probe_remote_shell(
    handle: &client::Handle<SshHandler>,
) -> (RemoteShellKind, Option<String>) {
    if let Ok(output) = exec_capture(handle, POSIX_SHELL_PROBE).await {
        if output.succeeded() && output.stdout.contains("__AI_TOOLBOX_POSIX_SHELL__") {
            let server_info = match exec_capture(handle, "uname -a").await {
                Ok(info) if info.succeeded() => {
                    let text = info.stdout.trim();
                    (!text.is_empty()).then(|| text.to_string())
                }
                _ => None,
            };
            return (RemoteShellKind::Posix, server_info);
        }
    }

    if let Ok(output) = exec_capture(handle, POWERSHELL_PROBE).await {
        let version = output.stdout.trim();
        if output.succeeded() && looks_like_powershell_version(version) {
            return (
                RemoteShellKind::WindowsPowerShell,
                Some(format!("PowerShell {}", version)),
            );
        }
    }

    if let Ok(output) = exec_capture(handle, CMD_PROBE).await {
        let info = output.stdout.trim();
        // A successful `cmd /c ver` already identifies the host as Windows;
        // the product banner itself may be localized.
        if output.succeeded() {
            return (
                RemoteShellKind::WindowsCmd,
                (!info.is_empty()).then(|| info.to_string()),
            );
        }
    }

    (RemoteShellKind::Unknown, None)
}

fn looks_like_powershell_version(value: &str) -> bool {
    !value.is_empty()
        && value.split('.').count() >= 2
        && value
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.')
}

/// Decode remote diagnostics. UTF-8 wins; otherwise Windows console output is
/// usually GBK (GB18030 superset), with UTF-16 BOMs handled explicitly.
fn decode_remote_text(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }

    if let Some(payload) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (decoded, _, _) = encoding_rs::UTF_16LE.decode(payload);
        return decoded.into_owned();
    }

    if let Some(payload) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (decoded, _, _) = encoding_rs::UTF_16BE.decode(payload);
        return decoded.into_owned();
    }

    let (decoded, _, _) = encoding_rs::GB18030.decode(bytes);
    decoded.into_owned()
}

/// 通过已有 SFTP 会话上传单个文件
pub async fn upload_file_via_sftp(
    sftp: &russh_sftp::client::SftpSession,
    local_path: &str,
    remote_path: &str,
) -> Result<(), String> {
    upload_file_via_sftp_with_parent(sftp, std::path::Path::new(local_path), remote_path, true)
        .await
}

/// 目录批量上传专用：父目录已经由遍历阶段创建，不再逐文件 `mkdir -p`。
async fn upload_file_via_sftp_without_parent(
    sftp: &russh_sftp::client::SftpSession,
    local_path: &std::path::Path,
    remote_path: &str,
) -> Result<(), String> {
    upload_file_via_sftp_with_parent(sftp, local_path, remote_path, false).await
}

async fn upload_file_via_sftp_with_parent(
    sftp: &russh_sftp::client::SftpSession,
    local_path: &std::path::Path,
    remote_path: &str,
    ensure_parent: bool,
) -> Result<(), String> {
    // 流式读写，避免把几百 MB 的插件二进制整体读进内存。
    let mut local_file = tokio::fs::File::open(local_path)
        .await
        .map_err(|e| format!("读取本地文件失败 {}: {}", local_path.display(), e))?;

    // 将 ~ 展开为绝对路径（SFTP 不支持 ~ 语法）
    let abs_remote_path = resolve_remote_path(sftp, remote_path).await?;

    // 确保远程父目录存在（单文件/模式上传需要，目录批量上传不需要）
    if ensure_parent {
        if let Some(parent) = parent_path(&abs_remote_path) {
            sftp_mkdir_p(sftp, &parent).await;
        }
    }

    // 打开远程文件写入
    let mut remote_file = sftp
        .open_with_flags(
            &abs_remote_path,
            russh_sftp::protocol::OpenFlags::CREATE
                | russh_sftp::protocol::OpenFlags::TRUNCATE
                | russh_sftp::protocol::OpenFlags::WRITE,
        )
        .await
        .map_err(|e| format!("打开远程文件失败 {}: {}", abs_remote_path, e))?;

    // 256 KiB 与 SFTP 单次写入上限接近，避免 tokio::io::copy 默认小缓冲
    // 把大文件拆成过多次往返。
    const UPLOAD_BUFFER_SIZE: usize = 256 * 1024;
    let mut buffer = vec![0u8; UPLOAD_BUFFER_SIZE];
    loop {
        let read = local_file
            .read(&mut buffer)
            .await
            .map_err(|e| format!("读取本地文件失败 {}: {}", local_path.display(), e))?;
        if read == 0 {
            break;
        }
        remote_file
            .write_all(&buffer[..read])
            .await
            .map_err(|e| format!("写入远程文件失败 {}: {}", abs_remote_path, e))?;
    }

    remote_file
        .flush()
        .await
        .map_err(|e| format!("刷新远程文件失败: {}", e))?;

    remote_file
        .shutdown()
        .await
        .map_err(|e| format!("关闭远程文件失败: {}", e))?;

    Ok(())
}

#[derive(Default)]
struct DirectoryUploadStats {
    skipped_excluded_dirs: usize,
}

const MAX_EXCLUDED_DIR_TRACE_LOGS: usize = 20;

fn is_excluded_dir_name(file_name: &str, excluded_names: &HashSet<String>) -> bool {
    excluded_names.contains(file_name)
}

fn relative_upload_path(base_dir: &std::path::Path, file_path: &std::path::Path) -> String {
    file_path
        .strip_prefix(base_dir)
        .unwrap_or(file_path)
        .to_string_lossy()
        .replace('\\', "/")
}

const DIRECTORY_UPLOAD_CONCURRENCY: usize = 8;

struct UploadEntry {
    local_path: std::path::PathBuf,
    remote_path: String,
    relative_path: String,
}

/// 第一遍遍历本地目录：创建远端目录并把要上传的文件收集起来。
/// 使用 tokio::fs::metadata 跟随符号链接，等同于 cp -rL 行为。
async fn collect_directory_uploads(
    sftp: &russh_sftp::client::SftpSession,
    base_dir: &std::path::Path,
    local_dir: &std::path::Path,
    remote_dir: &str,
    excluded_names: &HashSet<String>,
    stats: &mut DirectoryUploadStats,
    files: &mut Vec<UploadEntry>,
) -> Result<(), String> {
    // 创建远程目录（忽略已存在的错误）
    let _ = sftp.create_dir(remote_dir).await;

    let mut entries = tokio::fs::read_dir(local_dir)
        .await
        .map_err(|e| format!("读取本地目录失败 {}: {}", local_dir.display(), e))?;

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| format!("读取目录项失败: {}", e))?
    {
        let path = entry.path();
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|e| format!("获取文件元数据失败 {}: {}", path.display(), e))?;
        let file_name = entry.file_name().to_string_lossy().to_string();
        let remote_child = format!("{}/{}", remote_dir, file_name);

        if metadata.is_dir() {
            if is_excluded_dir_name(&file_name, excluded_names) {
                stats.skipped_excluded_dirs += 1;
                if stats.skipped_excluded_dirs <= MAX_EXCLUDED_DIR_TRACE_LOGS {
                    log::trace!(
                        "SSH directory upload skipped excluded directory: local_path={}, remote_path={}, exclude_name={}",
                        path.display(),
                        remote_child,
                        file_name
                    );
                }
                continue;
            }

            Box::pin(collect_directory_uploads(
                sftp,
                base_dir,
                &path,
                &remote_child,
                excluded_names,
                stats,
                files,
            ))
            .await?;
        } else if metadata.is_file() {
            files.push(UploadEntry {
                relative_path: relative_upload_path(base_dir, &path),
                local_path: path,
                remote_path: remote_child,
            });
        }
    }

    Ok(())
}

/// 第二遍并发上传文件。目录已经由第一遍创建好，这里不再为每个文件执行
/// `mkdir -p`；大量小文件时这能省掉每文件数次的额外 SFTP 往返。
async fn upload_collected_files(
    sftp: &Arc<russh_sftp::client::SftpSession>,
    files: &[UploadEntry],
    current_file_reporter: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Result<(), String> {
    for chunk in files.chunks(DIRECTORY_UPLOAD_CONCURRENCY) {
        let uploads = chunk.iter().map(|file| {
            let sftp = sftp.clone();
            async move {
                if let Some(reporter) = current_file_reporter {
                    reporter(file.relative_path.clone());
                }
                upload_file_via_sftp_without_parent(&sftp, &file.local_path, &file.remote_path)
                    .await
            }
        });
        futures_util::future::try_join_all(uploads).await?;
    }
    Ok(())
}

/// 将远程路径中的 ~ 和 $HOME 展开为绝对路径
/// SFTP 协议不支持 shell 变量或 ~ 语法，需要用 canonicalize 获取 home 路径
async fn resolve_remote_path(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<String, String> {
    if path.starts_with("~/") || path == "~" || path.contains("$HOME") {
        let home = sftp
            .canonicalize(".")
            .await
            .map_err(|e| format!("获取远程 home 路径失败: {}", e))?;
        let result = path.replacen("~", &home, 1).replace("$HOME", &home);
        Ok(result)
    } else {
        Ok(path.to_string())
    }
}

/// 获取远程路径的父目录
fn parent_path(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    if let Some(pos) = trimmed.rfind('/') {
        if pos == 0 {
            Some("/".to_string())
        } else {
            Some(trimmed[..pos].to_string())
        }
    } else {
        None
    }
}

/// 递归创建远程目录（类似 mkdir -p）
async fn sftp_mkdir_p(sftp: &russh_sftp::client::SftpSession, path: &str) {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut current = String::new();
    for part in parts {
        current = format!("{}/{}", current, part);
        let _ = sftp.create_dir(&current).await;
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        // 在 Drop 中不能 async，直接丢弃 handle 让 russh 自行清理
        self.handle.take();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decode_remote_text, format_connect_error_for_platform, is_excluded_dir_name,
        looks_like_powershell_version, next_health_check_delay, parse_remote_uid,
        relative_upload_path, MACOS_EHOSTUNREACH,
    };
    use std::collections::HashSet;
    use std::path::Path;
    use std::time::Duration;

    #[test]
    fn decodes_gbk_windows_diagnostics() {
        // "命令语法不正确。" encoded as GBK.
        let gbk = [
            195, 252, 193, 238, 211, 239, 183, 168, 178, 187, 213, 253, 200, 183, 161, 163,
        ];
        assert_eq!(decode_remote_text(&gbk), "命令语法不正确。");
    }

    #[test]
    fn keeps_utf8_diagnostics_unchanged() {
        assert_eq!(
            decode_remote_text("命令语法不正确。".as_bytes()),
            "命令语法不正确。"
        );
    }

    #[test]
    fn decodes_utf16le_with_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for code_unit in "Windows".encode_utf16() {
            bytes.extend_from_slice(&code_unit.to_le_bytes());
        }
        assert_eq!(decode_remote_text(&bytes), "Windows");
    }

    #[test]
    fn recognizes_powershell_version_output() {
        assert!(looks_like_powershell_version("5.1.20348.2849"));
        assert!(!looks_like_powershell_version(""));
        assert!(!looks_like_powershell_version("5.1 LTS"));
        assert!(!looks_like_powershell_version("Windows"));
    }

    #[test]
    fn matches_excluded_directory_by_name_segment_only() {
        let excluded = HashSet::from(["cache".to_string(), ".venv".to_string()]);

        assert!(is_excluded_dir_name("cache", &excluded));
        assert!(is_excluded_dir_name(".venv", &excluded));
        assert!(!is_excluded_dir_name("plugin-cache", &excluded));
        assert!(!is_excluded_dir_name("cache/nested", &excluded));
    }

    #[test]
    fn parses_remote_uid_only_from_numeric_output() {
        assert_eq!(parse_remote_uid("0\n"), Some(0));
        assert_eq!(parse_remote_uid("1000\n"), Some(1000));
        assert_eq!(parse_remote_uid(""), None);
        assert_eq!(parse_remote_uid("uid=0(root) gid=0(root)"), None);
        assert_eq!(parse_remote_uid("root"), None);
    }

    #[test]
    fn reports_directory_upload_paths_relative_to_mapping_root() {
        let base = Path::new("/tmp/plugins");
        let file = Path::new("/tmp/plugins/marketplace/cache.json");

        assert_eq!(relative_upload_path(base, file), "marketplace/cache.json");
    }

    #[test]
    fn annotates_macos_ehostunreach_as_local_network_privacy_block() {
        let err = russh::Error::IO(std::io::Error::from_raw_os_error(MACOS_EHOSTUNREACH));

        let macos_msg = format_connect_error_for_platform("192.168.1.224", 22, &err, true);
        assert!(
            macos_msg.starts_with(
                "连接到 192.168.1.224:22 失败（可能被 macOS 本地网络权限拦截）: "
            ),
            "unexpected macOS error message: {macos_msg}"
        );

        let non_macos_msg = format_connect_error_for_platform("192.168.1.224", 22, &err, false);
        assert!(
            non_macos_msg.starts_with("连接到 192.168.1.224:22 失败: "),
            "unexpected non-macOS error message: {non_macos_msg}"
        );
    }

    #[test]
    fn keeps_other_macos_connect_errors_unmodified() {
        let err = russh::Error::IO(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "Connection refused",
        ));

        let msg = format_connect_error_for_platform("192.168.1.224", 22, &err, true);
        assert_eq!(msg, "连接到 192.168.1.224:22 失败: Connection refused");
    }

    #[test]
    fn backs_off_health_check_interval_on_consecutive_failures() {
        assert_eq!(next_health_check_delay(0), Duration::from_secs(60));
        assert_eq!(next_health_check_delay(1), Duration::from_secs(120));
        assert_eq!(next_health_check_delay(2), Duration::from_secs(240));
        assert_eq!(next_health_check_delay(3), Duration::from_secs(480));
        assert_eq!(next_health_check_delay(4), Duration::from_secs(600));
        assert_eq!(next_health_check_delay(20), Duration::from_secs(600));
    }
}
