//! The web configuration editor mounted at `/ui` on the daemon's address.

use accord_core::config;
use accordd::{Args, Service};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("reqwest client")
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_is_served_and_guarded() {
    let home = tempfile::tempdir().expect("tempdir");
    let mut a = Args::for_home(home.path());
    a.bind = Some("127.0.0.1:0".parse().expect("addr"));
    a.no_scheduler = true;
    let ct = CancellationToken::new();
    let svc = Service::start(&a, ct.clone()).await.expect("start");
    let token = config::read_user_token(home.path()).expect("token");
    let ui = svc.ui_url();
    assert!(ui.ends_with("/ui/"), "{ui}");
    let c = http();

    // The page itself is public (it holds no data).
    let r = c.get(&ui).send().await.expect("get /ui/");
    assert_eq!(r.status().as_u16(), 200);
    let body = r.text().await.expect("body");
    assert!(
        body.contains("<html") || body.contains("<!doctype"),
        "{body}"
    );

    // The API needs the user token.
    let api = format!("{ui}api/plans");
    let r = c.get(&api).send().await.expect("get api");
    assert_eq!(r.status().as_u16(), 401);
    let r = c
        .get(&api)
        .bearer_auth("wrong")
        .send()
        .await
        .expect("get api");
    assert_eq!(r.status().as_u16(), 401);
    let r = c
        .get(&api)
        .bearer_auth(&token)
        .send()
        .await
        .expect("get api");
    assert_eq!(r.status().as_u16(), 200);
    let plans: Value = r.json().await.expect("json");
    let text = plans.to_string();
    for name in ["full", "standard", "quick", "planning"] {
        assert!(text.contains(name), "{text}");
    }

    let r = c
        .get(format!("{ui}api/status"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("status");
    assert_eq!(r.status().as_u16(), 200);
    let st: Value = r.json().await.expect("json");
    assert_eq!(st, json!({"problems": [], "outside_edits": []}));

    // A save through the editor is a commit by the web editor in the
    // daemon's shared repository.
    let r = c
        .put(format!("{ui}api/plans/docs"))
        .bearer_auth(&token)
        .json(&json!({
            "yaml": "version: 1\nname: docs\ndescription: d\nuse_when: u\nacceptance: user\nagents:\n  writer:\n    profile: claude\nphases:\n  - id: write\n    kind: implement\n    agent: writer\n",
            "message": "from the editor"
        }))
        .send()
        .await
        .expect("save");
    let status = r.status().as_u16();
    let saved: Value = r.json().await.expect("json");
    assert_eq!(status, 200, "{saved}");
    let h = svc
        .config_repo()
        .history(Some("plans/docs.yaml"), 5)
        .expect("history");
    assert_eq!(h.len(), 1);
    assert!(h[0].subject.contains("web editor"), "{}", h[0].subject);

    // Foreign Host (DNS rebinding) and foreign Origin are refused.
    let r = c
        .get(&api)
        .bearer_auth(&token)
        .header("host", "evil.example")
        .send()
        .await
        .expect("get api");
    assert_eq!(r.status().as_u16(), 403);
    let r = c
        .get(&ui)
        .header("host", "evil.example")
        .send()
        .await
        .expect("get ui");
    assert_eq!(r.status().as_u16(), 403);
    let r = c
        .get(&api)
        .bearer_auth(&token)
        .header("origin", "https://evil.example")
        .send()
        .await
        .expect("get api");
    assert_eq!(r.status().as_u16(), 403);

    ct.cancel();
    svc.wait().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread")]
async fn editor_move_serves_new_address_and_failed_update_keeps_it_live() {
    let dir = tempfile::tempdir().unwrap();
    let mut args = Args::for_home(dir.path());
    args.bind = Some("127.0.0.1:0".parse().unwrap());
    args.no_scheduler = true;
    let stop = CancellationToken::new();
    let svc = Service::start(&args, stop.clone()).await.unwrap();
    let owner = config::read_user_token(dir.path()).unwrap();
    let old = svc.ui_url();
    let c = http();
    let preferred = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let port = accord_mcp::set_editor_port(svc.url(), &owner, None, preferred)
        .await
        .unwrap();
    let new = svc.ui_url();
    assert_ne!(old, new);
    assert_eq!(c.get(old).send().await.unwrap().status(), 404);
    assert_eq!(c.get(&new).send().await.unwrap().status(), 200);
    assert_eq!(
        c.get(format!("{new}api/tools"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let preference = dir.path().join(config::UI_PORT_FILE);
    std::fs::create_dir(dir.path().join("backup")).unwrap();
    std::fs::rename(&preference, dir.path().join("backup/preference")).unwrap();
    std::fs::create_dir(&preference).unwrap();
    assert!(
        accord_mcp::set_editor_port(svc.url(), &owner, None, 19500)
            .await
            .is_err()
    );
    assert_eq!(svc.ui_url(), new);
    assert_eq!(c.get(new).send().await.unwrap().status(), 200);
    stop.cancel();
    svc.wait().await.unwrap();
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
}
