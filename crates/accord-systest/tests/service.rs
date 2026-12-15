//! Service unit rendering through the installed CLI, without a service manager.

use std::os::unix::fs::PermissionsExt;

use accord_systest::{Sandbox, cli};

#[tokio::test]
async fn service_unit_renders_literal_paths_without_installing_anything() {
    let sb = Sandbox::new();
    let data = sb.path("data %h");
    let daemon = sb.path("accordd \"%n\" $literal");
    std::fs::write(&daemon, "#!/bin/sh\nexit 97\n").unwrap();
    std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o700)).unwrap();
    let daemon = daemon.to_str().unwrap();

    let result = cli(
        &data,
        &[
            "service",
            "unit",
            "--label",
            "test.render",
            "--accordd",
            daemon,
        ],
    )
    .await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    for line in [
        "[Unit]",
        "[Service]",
        "[Install]",
        "UMask=0077",
        "WantedBy=default.target",
    ] {
        assert!(
            result.stdout.lines().any(|actual| actual == line),
            "{line}: {}",
            result.stdout
        );
    }
    assert!(result.stdout.contains("test.render.service"));
    assert!(result.stdout.contains(r#"accordd \"%%n\" $literal"#));
    assert!(result.stdout.contains(r#"/data %%h""#));
    assert!(!data.exists());

    let invalid = cli(
        &data,
        &[
            "service",
            "unit",
            "--label",
            "../outside",
            "--accordd",
            daemon,
        ],
    )
    .await;
    assert_ne!(invalid.code, 0);
    assert!(
        invalid.stderr.contains("invalid systemd service label"),
        "{invalid:?}"
    );
    assert!(!data.exists());
}
