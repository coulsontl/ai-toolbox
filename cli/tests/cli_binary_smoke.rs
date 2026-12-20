//! Runs the compiled binary (not an in-process parser) so the OS main-thread
//! stack size is exercised: on Windows debug builds clap's generated parser
//! overflows the default 1 MiB stack unless `main` moves parsing to a larger
//! worker thread.

use std::process::Command;

#[test]
fn binary_parses_version_and_plugin_help_on_the_main_thread_stack() {
    let binary = env!("CARGO_BIN_EXE_aitoolbox");
    for args in [
        vec!["--version"],
        vec!["plugin", "search", "config", "--help"],
        vec!["plugin", "channel-sort", "--help"],
    ] {
        let output = Command::new(binary)
            .args(&args)
            .output()
            .expect("run aitoolbox binary");
        assert!(
            output.status.success(),
            "`aitoolbox {}` failed with {:?}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
