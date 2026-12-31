use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

// Exercise the generated AutoUI handlers and production bridge. Only the
// upstream AutoMan responses are simulated. No installed files are touched.
#[test]
fn uninstall_and_reinstall_notices_follow_the_current_action() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_url = format!("http://{}", upstream.local_addr().unwrap());
    let service = thread::spawn(move || {
        let target = json!({"provider":"auto-pacs","package_id":"demo","scope":"user"});
        let app = json!({"provider":"auto-pacs","package_id":"demo","scope":"user",
            "version":"1.0","ownership":"managed","install_path":"demo-dir"});
        let old = json!({"task_id":"old","id":"other","op":"install","state":"failed",
            "created_at_ms":1});
        let done = json!({"task_id":"new","id":"demo","op":"uninstall","state":"succeeded",
            "target":target,"before":app,"created_at_ms":2});
        let shell = json!({"provider":"auto-pacs","package_id":"ash","scope":"user","version":"0.5.2"});
        let catalog = json!({"catalog_revision":"v1","entries":[{
            "id":"ash","title":"AutoShell","mapping":shell,
            "actions":["install"],"availability":"supported"
        }]});
        let present = json!({"entries":[app]});
        let tasks = json!({"tasks":[old,done]});
        for (endpoint, body) in [
            (
                "/api/health",
                json!({"interface":"auto.install/1","schema_version":1,"status":"ok"}),
            ),
            ("/api/catalog", catalog.clone()),
            ("/api/inventory", present.clone()),
            ("/api/tasks", json!({"tasks":[old]})),
            (
                "/api/plan",
                json!({"plan_id":"p","op":"uninstall","target":target,
                "id":"demo","title":"Demo","catalog_revision":"v1","expires_at_ms":4102444800000_i64}),
            ),
            (
                "/api/submit",
                json!({"task_id":"new","status":"created","state":"queued"}),
            ),
            ("/api/inventory", present.clone()),
            ("/api/tasks", tasks.clone()),
            // First poll sees success but the inventory hasn't caught up yet.
            ("/api/inventory", present),
            ("/api/tasks", tasks.clone()),
            ("/api/catalog", catalog.clone()),
            ("/api/inventory", json!({"entries":[]})),
            ("/api/tasks", tasks),
            ("/api/catalog", catalog),
            (
                "/api/plan",
                json!({"code":"state_changed","message":"请刷新目录"}),
            ),
            (
                "/api/plan",
                json!({"plan_id":"reinstall","op":"install","target":shell,
                    "id":"ash","title":"AutoShell","catalog_revision":"v1",
                    "expires_at_ms":4102444800000_i64,"requires_elevation":false}),
            ),
            (
                "/api/submit",
                json!({"error":{"code":"state_changed",
                    "message":r"launcher path is already occupied: D:\auto\bin\ash.exe"}}),
            ),
        ] {
            let (mut stream, _) = upstream.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert_eq!(
                first.split_whitespace().nth(1).unwrap().split('?').next(),
                Some(endpoint)
            );
            let mut length = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(size) = line.strip_prefix("Content-Length: ") {
                    length = size.parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let status = if body.get("code").is_some() || body.get("error").is_some() {
                "409 Conflict"
            } else {
                "200 OK"
            };
            let data = body.to_string();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            )
            .unwrap();
        }
    });
    let base = auto_store_bridge::start(auto_store_bridge::Config {
        service_url,
        session_cred: "test".into(),
        timeout: Duration::from_secs(2),
    })
    .unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    BRIDGE.set((client, base)).unwrap();
    let mut app = App::default();
    app.on(AppMsg::TabInstalled);
    assert_eq!(app.installed_count, 1);
    app.on(AppMsg::RequestUninstall("demo".into()));
    assert!(app.has_plan && app.plan_can_confirm);
    assert_eq!(app.active_tab, "installed");
    app.on(AppMsg::ConfirmInstall);
    assert!(!app.has_plan && app.uninstall_pending);
    assert_eq!(app.active_tab, "installed");
    assert_eq!(app.tasks[0].task_id, "new");
    assert_eq!(app.tasks[0].target_version, "1.0");
    assert_eq!(app.active_tasks_count, 0);
    app.on(AppMsg::Tick);
    assert_eq!(app.toast_ticks, 0);
    assert!(app.uninstall_pending);
    app.on(AppMsg::Tick);
    app.on(AppMsg::Tick);
    assert_eq!(app.active_tab, "installed");
    assert_eq!(app.installed_count, 0);
    assert!(app.tasks[0].verified && app.toast_success && !app.uninstall_pending);
    assert_eq!(app.toast_message, "Demo 卸载成功");
    assert!(format!("{:?}", app.view()).contains("Demo 卸载成功"));
    for _ in 0..6 {
        app.on(AppMsg::Tick);
    }
    assert_eq!(app.toast_ticks, 0);
    assert!(!format!("{:?}", app.view()).contains("Demo 卸载成功"));
    assert_eq!(app.active_tab, "installed");
    app.on(AppMsg::TabDiscover);
    app.on(AppMsg::QuickInstall("ash".into()));
    assert!(!app.toast_success && app.toast_ticks > 0);
    assert!(app.toast_message.contains("请刷新目录"));
    app.on(AppMsg::QuickInstall("ash".into()));
    assert_eq!(app.active_tab, "discover");
    assert!(!app.toast_success && app.toast_ticks > 0 && !app.has_plan);
    assert!(app.toast_message.contains(r"D:\auto\bin\ash.exe"));
    assert!(format!("{:?}", app.view()).contains("启动器路径已被其他文件占用"));
    assert_eq!(app.tasks[0].task_id, "new");
    service.join().unwrap();
}
