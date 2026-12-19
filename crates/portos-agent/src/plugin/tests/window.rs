use super::*;

#[test]
fn a_window_that_cannot_open_is_a_typed_error_and_none_is_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("no-such-window");
    let mut none = Window {
        program: program.clone(),
        url: "http://127.0.0.1:1/".into(),
        data: dir.path().join("webview"),
        wanted: false,
        camera: false,
        wifedive: false,
        call_wav: None,
        child: None,
    };
    none.open().unwrap();
    assert!(!none.running());
    let mut window = Window {
        program,
        url: "http://127.0.0.1:1/".into(),
        data: dir.path().join("webview"),
        wanted: true,
        camera: false,
        wifedive: false,
        call_wav: None,
        child: None,
    };
    let e = window.open().unwrap_err();
    assert_eq!(reason(&e), Some("AVATAR_WINDOW_FAILED"));
    assert_eq!(e.kind(), Some("UNAVAILABLE"));
    window.close();
}

#[test]
fn the_window_is_given_its_webview_data_folder() {
    let data = Path::new("/h/instances/agent/data");
    assert_eq!(webview_data_dir(data), data.join("webview"));
    let args = |camera, wifedive| {
        let c = window_command(Path::new("portos-avatar"), "http://127.0.0.1:1/?t=x", &webview_data_dir(data), camera, wifedive, None);
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    let folder = webview_data_dir(data).display().to_string();
    assert_eq!(args(false, false), ["http://127.0.0.1:1/?t=x", "--data", folder.as_str(), "--exit-with-stdin"]);
    assert_eq!(args(true, false), ["http://127.0.0.1:1/?t=x", "--data", folder.as_str(), "--exit-with-stdin", "--camera"]);
    // wifedive: out of screen capture, off the keyboard.
    assert_eq!(args(false, true), ["http://127.0.0.1:1/?t=x", "--data", folder.as_str(), "--exit-with-stdin", "--wifedive"]);
    let c = window_command(Path::new("portos-avatar"), "http://x/", &webview_data_dir(data), false, false, Some(Path::new("/t/say.wav")));
    let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args[args.len() - 2..], ["--call-wav", "/t/say.wav"]);
}

/// The window a droid opens keeps its webview data under the instance's
/// data folder, and nothing is written beside its executable (which is in
/// the installed plugin release): the fake window writes where `WebView2`
/// would, `<exe>.WebView2` without `--data`.
#[tokio::test]
async fn the_window_writes_its_webview_data_under_the_instance_not_beside_itself() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("home").join("instances").join("agent").join("data");
    let bin = dir.path().join("release").join("bin");
    std::fs::create_dir_all(data.join("codex")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let window = bin.join(exe("portos-avatar"));
    std::fs::copy(workspace_bin("portos-fake-window"), &window).unwrap();
    let paths = Paths {
        codex_home: data.join("codex"),
        codex: dir.path().join("no-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: window,
        avatar_data: webview_data_dir(&data),
        character: Ok(None),
        own_codex_home: None,
    };
    let settings = Settings::from_config(&json!({"avatar": "window", "wake_engine": "off", "session_idle_seconds": 5})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    // The fake writes its record and exits.
    window_exited(&droid).await;
    let record = webview_data_dir(&data).join("args.json");
    let args: Vec<String> = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    let folder = webview_data_dir(&data).display().to_string();
    assert_eq!(args, [droid.url().unwrap(), "--data", folder.as_str(), "--exit-with-stdin"]);
    let beside: Vec<String> = std::fs::read_dir(&bin).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(beside, [exe("portos-avatar")], "only the window executable is in its folder");
}

/// Waits until the droid's window process has exited.
async fn window_exited(droid: &Droid) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while lock_window(&droid.window).running() {
        assert!(std::time::Instant::now() < deadline, "the window did not exit");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The user closing the window (its close button ends the process cleanly,
/// as the fake window does at once): the droid keeps running, does not
/// open the window again by itself, and `show-avatar` (the tray's Open
/// droid) opens it again.
#[tokio::test]
async fn a_closed_window_stays_closed_until_show_avatar() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("home").join("instances").join("agent").join("data");
    std::fs::create_dir_all(data.join("codex")).unwrap();
    let paths = Paths {
        codex_home: data.join("codex"),
        codex: workspace_bin("portos-fake-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: workspace_bin("portos-fake-window"),
        avatar_data: webview_data_dir(&data),
        character: Ok(None),
        own_codex_home: None,
    };
    let settings = Settings::from_config(&json!({"avatar": "window", "wake_engine": "off", "session_idle_seconds": 5})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    let record = webview_data_dir(&data).join("args.json");
    window_exited(&droid).await;
    assert!(record.is_file(), "the window opened at start");
    std::fs::remove_file(&record).unwrap();
    // Codex starting and the droid going idle come after the window closed:
    // the droid works on without it, and has not opened it again.
    until(&droid, "idle", |s| s.state == "idle").await;
    assert!(!record.exists(), "the droid opened the closed window by itself");
    assert_eq!(droid.status().problem, None);
    droid.handle().show_avatar().await.unwrap();
    window_exited(&droid).await;
    assert!(record.is_file(), "show-avatar opened the window again");
}

/// `voice = "realtime"` refused by the stock Codex: the page's call fails
/// with what to do, the droid's status says so, and the doctor's evidence
/// is kept.
#[tokio::test]
async fn the_stock_codex_refusing_the_realtime_voice_is_reported_and_kept() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let dir = tempfile::tempdir().unwrap();
    let codex_home = dir.path().join("codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("fake-stock"), "").unwrap();
    let codex = workspace_bin("portos-fake-codex");
    let paths = Paths {
        codex_home,
        codex: codex.clone(),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
        own_codex_home: None,
    };
    let settings =
        Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "session_idle_seconds": 30, "voice": "realtime"})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    until(&droid, "idle", |s| s.state == "idle").await;
    droid.handle().start_session(None, Origin::PortOs).await.unwrap();

    let url = droid.url().unwrap().to_owned();
    let (host, token) = url.trim_start_matches("http://").split_once("/?t=").unwrap();
    let offer = b"v=0 offer";
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    let head = format!("POST /v1/call?t={token} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", offer.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(offer).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut reply)).await.unwrap().unwrap();
    assert!(reply.starts_with("HTTP/1.1 502") && reply.contains("voice = \"live\""), "{reply}");

    let s = until(&droid, "the problem", |s| s.problem.as_deref().is_some_and(|p| p.contains("patched Codex"))).await;
    assert!(s.problem.unwrap().contains("AVAS"));
    let evidence = std::fs::read_to_string(dir.path().join(crate::doctor::REALTIME_EVIDENCE)).unwrap();
    let evidence: crate::doctor::RealtimeEvidence = serde_json::from_str(&evidence).unwrap();
    assert_eq!((evidence.codex, evidence.works), (codex, false));
    assert!(evidence.refusal.unwrap().contains("AVAS"));
}
