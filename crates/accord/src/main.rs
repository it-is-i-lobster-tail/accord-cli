//! The `accord` binary.

#![forbid(unsafe_code)]

#[tokio::main]
async fn main() {
    let code = accord_cli::run(std::env::args_os(), accord_cli::Io::std()).await;
    std::process::exit(code);
}
