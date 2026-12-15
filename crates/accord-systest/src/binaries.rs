//! Shared by both black-box suites. Each suite still uses its own worker.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Executables from one Cargo build.
#[derive(Debug, Clone)]
pub struct Bins {
    /// Coordinator daemon.
    pub accordd: PathBuf,
    /// Owner CLI and MCP bridge.
    pub accord: PathBuf,
    /// This suite's scripted adapter.
    pub fakeworker: PathBuf,
}

/// CI supplies a prebuilt directory to avoid rebuilding in every test
/// process. Standalone package tests build the matching profile on demand.
pub fn binaries(worker: &str) -> &'static Bins {
    static BINS: OnceLock<Bins> = OnceLock::new();
    BINS.get_or_init(|| {
        let dir = match std::env::var_os("ACCORD_TEST_BIN_DIR") {
            Some(dir) => {
                let dir = PathBuf::from(dir);
                assert!(dir.is_absolute(), "ACCORD_TEST_BIN_DIR must be absolute");
                dir
            }
            None => {
                let exe = std::env::current_exe().expect("current test executable");
                let dir = exe.parent().and_then(Path::parent).expect("Cargo profile");
                let mut cargo =
                    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
                cargo.current_dir(env!("CARGO_MANIFEST_DIR")).args([
                    "build",
                    "--locked",
                    "--bins",
                    "-p",
                    "accordd",
                    "-p",
                    "accord",
                    "-p",
                    env!("CARGO_PKG_NAME"),
                ]);
                if dir.ends_with("release") {
                    cargo.arg("--release");
                }
                let out = cargo.output().expect("build test binaries");
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
                dir.to_owned()
            }
        };
        let binary = |name: &str| {
            let path = dir.join(name);
            assert!(path.is_file(), "missing {}", path.display());
            path
        };
        Bins {
            accordd: binary("accordd"),
            accord: binary("accord"),
            fakeworker: binary(worker),
        }
    })
}
