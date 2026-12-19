//! Platform process-tree primitives for the Bun plugin host.
//!
//! Killing the Bun process alone leaves the daemons and helpers a plugin
//! spawned (for example a browser or a local service started with `unref`)
//! running with no parent to stop them. On Windows the host process is put in
//! a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`; on Unix it is made
//! the leader of its own process group and `SIGKILL` is sent to the whole
//! group. Both follow Magpie's `internal/proc/tree_*.go`.

use tokio::process::Child;

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    use tokio::process::Child;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// A Job Object holding the host process and every process it spawns.
    ///
    /// `job` stores the raw handle as an integer so the tree is `Send` and can
    /// live inside the host state mutex. If Windows refuses to create or assign
    /// the job (a restricted outer job, or a process that exited immediately),
    /// the tree degrades safely: the handle is closed and callers still kill
    /// the direct child process.
    pub struct ProcessTree {
        job: Option<usize>,
        pid: u32,
    }

    impl ProcessTree {
        pub fn configure_command(_command: &mut tokio::process::Command) {}

        pub fn attach(child: &Child) -> Self {
            let pid = child.id().unwrap_or(0);
            let mut tree = Self { job: None, pid };
            if pid == 0 {
                return tree;
            }
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    log::debug!(
                        "Failed to create a Job Object for the plugin host (pid {pid}): {}",
                        std::io::Error::last_os_error()
                    );
                    return tree;
                }
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if configured == 0 {
                    log::debug!(
                        "Failed to configure the Job Object for the plugin host (pid {pid}): {}",
                        std::io::Error::last_os_error()
                    );
                    CloseHandle(job);
                    return tree;
                }
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if process.is_null() {
                    log::debug!(
                        "Failed to open the plugin host process (pid {pid}) for its Job Object: {}",
                        std::io::Error::last_os_error()
                    );
                    CloseHandle(job);
                    return tree;
                }
                let assigned = AssignProcessToJobObject(job, process);
                CloseHandle(process);
                if assigned == 0 {
                    // Nested jobs may be disallowed by the outer process or
                    // the host may have exited already; the direct-child kill
                    // remains as the fallback.
                    log::debug!(
                        "Failed to assign the plugin host process (pid {pid}) to its Job Object: {}",
                        std::io::Error::last_os_error()
                    );
                    CloseHandle(job);
                    return tree;
                }
                tree.job = Some(job as usize);
            }
            tree
        }

        /// Terminate every process in the job and close the handle.
        pub fn kill(&mut self) {
            let Some(raw) = self.job.take() else {
                return;
            };
            let job = raw as HANDLE;
            unsafe {
                if TerminateJobObject(job, 1) == 0 {
                    log::debug!(
                        "TerminateJobObject failed for the plugin host (pid {}): {}",
                        self.pid,
                        std::io::Error::last_os_error()
                    );
                }
                CloseHandle(job);
            }
        }

        /// The job handle is closed and its processes are already terminated by
        /// [`Self::kill`]; nothing is left to arm.
        pub fn disarm(&mut self) {
            self.job = None;
        }
    }
}

#[cfg(unix)]
mod platform {
    use tokio::process::Child;

    /// The process group led by the host process.
    pub struct ProcessTree {
        pgid: Option<i32>,
    }

    impl ProcessTree {
        /// Put the host in a process group of its own before it starts, so
        /// every process it spawns inherits that group unless it creates a new
        /// session deliberately.
        pub fn configure_command(command: &mut tokio::process::Command) {
            command.process_group(0);
        }

        pub fn attach(child: &Child) -> Self {
            let pgid = child
                .id()
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|pgid| *pgid > 1);
            Self { pgid }
        }

        /// Send `SIGKILL` to every process in the host's process group.
        pub fn kill(&mut self) {
            let Some(pgid) = self.pgid else {
                return;
            };
            if pgid <= 1 {
                return;
            }
            let result = unsafe { libc::kill(-pgid, libc::SIGKILL) };
            if result != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    log::debug!("Failed to kill plugin host process group {pgid}: {error}");
                }
            }
        }

        /// Stop tracking the group so a later drop cannot signal a recycled
        /// process-group id.
        pub fn disarm(&mut self) {
            self.pgid = None;
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use tokio::process::Child;

    /// Targets without process-group or Job Object support only kill the
    /// direct child.
    pub struct ProcessTree;

    impl ProcessTree {
        pub fn configure_command(_command: &mut tokio::process::Command) {}

        pub fn attach(_child: &Child) -> Self {
            Self
        }

        pub fn kill(&mut self) {}

        pub fn disarm(&mut self) {}
    }
}

pub use platform::ProcessTree;

/// Prepare `command` so the process it starts owns a process tree.
pub fn configure_command(command: &mut tokio::process::Command) {
    ProcessTree::configure_command(command);
}

/// Attach to a just-spawned child and start owning its process tree.
pub fn attach(child: &Child) -> ProcessTree {
    ProcessTree::attach(child)
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const ROOT_PID_FILE_ENV: &str = "AI_TOOLBOX_PROC_TREE_TEST_ROOT_PID_FILE";
    const GRANDCHILD_PID_FILE_ENV: &str = "AI_TOOLBOX_PROC_TREE_TEST_GRANDCHILD_PID_FILE";

    /// Helper process: spawns a grandchild and waits for it so the tree stays
    /// alive until the Job Object / process group is killed.
    #[test]
    #[ignore = "helper process for proc_tree tests"]
    fn proc_tree_helper_root() {
        let Ok(root_pid_file) = std::env::var(ROOT_PID_FILE_ENV) else {
            return;
        };
        let grandchild_pid_file =
            std::env::var(GRANDCHILD_PID_FILE_ENV).expect("grandchild pid file env");
        let exe = std::env::current_exe().expect("current test executable");
        let mut grandchild = std::process::Command::new(exe)
            .args(["--ignored", "--nocapture", "proc_tree_helper_grandchild"])
            .env(GRANDCHILD_PID_FILE_ENV, grandchild_pid_file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn grandchild helper");
        let _ = std::fs::write(&root_pid_file, std::process::id().to_string());
        let _ = grandchild.wait();
    }

    /// Helper process: records its pid and sleeps until the tree is killed.
    #[test]
    #[ignore = "helper process for proc_tree tests"]
    fn proc_tree_helper_grandchild() {
        let Ok(pid_file) = std::env::var(GRANDCHILD_PID_FILE_ENV) else {
            return;
        };
        let _ = std::fs::write(&pid_file, std::process::id().to_string());
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    async fn wait_for_pid_file(path: &std::path::Path) -> u32 {
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    return pid;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("pid file '{}' was not written", path.display());
    }

    #[cfg(windows)]
    fn process_is_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        };
        if pid == 0 {
            return false;
        }
        unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if handle.is_null() {
                return false;
            }
            let wait = WaitForSingleObject(handle, 0);
            CloseHandle(handle);
            wait == WAIT_TIMEOUT
        }
    }

    #[cfg(unix)]
    fn process_is_alive(pid: u32) -> bool {
        if pid == 0 || pid > i32::MAX as u32 {
            return false;
        }
        #[cfg(target_os = "linux")]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some((_, after)) = stat.rsplit_once(')') {
                if after.trim_start().starts_with('Z') {
                    return false;
                }
            }
        }
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[cfg(not(any(unix, windows)))]
    fn process_is_alive(_pid: u32) -> bool {
        false
    }

    async fn wait_until_dead(pid: u32) {
        for _ in 0..100 {
            if !process_is_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("process {pid} survived the process-tree kill");
    }

    #[tokio::test]
    async fn killing_the_tree_ends_the_child_and_its_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let root_pid_file = dir.path().join("root.pid");
        let grandchild_pid_file = dir.path().join("grandchild.pid");
        let exe = std::env::current_exe().expect("current test executable");

        let mut command = tokio::process::Command::new(exe);
        command
            .args(["--ignored", "--nocapture", "proc_tree_helper_root"])
            .env(ROOT_PID_FILE_ENV, &root_pid_file)
            .env(GRANDCHILD_PID_FILE_ENV, &grandchild_pid_file)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        configure_command(&mut command);
        let mut child = command.spawn().expect("spawn helper root");
        let mut tree = attach(&child);

        let root_pid = wait_for_pid_file(&root_pid_file).await;
        let grandchild_pid = wait_for_pid_file(&grandchild_pid_file).await;
        assert_ne!(root_pid, grandchild_pid);
        assert!(process_is_alive(root_pid), "helper root must be running");
        assert!(
            process_is_alive(grandchild_pid),
            "helper grandchild must be running"
        );

        tree.kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        tree.disarm();

        assert!(!process_is_alive(root_pid), "helper root survived");
        wait_until_dead(grandchild_pid).await;
    }
}
