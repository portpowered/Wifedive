use super::*;

/// A stand-in for Echo's VRM runtime (`vrm.js`): a canvas over the stage it
/// is given, as the runtime's, drawn at once. It keeps what it was given:
/// the model's JSON, the end of its binary chunk, the stage's size and
/// each emote it was told to play, by agent, with where it would fetch it. As
/// three.js does, it announces its scene to `__THREE_DEVTOOLS__` when made,
/// and the model's `MToon` materials (a surface and its outline pass, with a
/// rim) are added to it before the first frame.
const FAKE_VRM: &str = r"
window.fakeVrm = { models: [], emotions: [] };
window.echoVrm = {
  mount(o) {
    const canvas = document.createElement('canvas');
    canvas.className = 'pack-vrm';
    o.stage.append(canvas);
    let gone = false;
    const scene = new EventTarget();
    scene.isScene = true;
    scene.children = [];
    scene.traverse = (f) => { f(scene); scene.children.forEach((c) => c.traverse(f)); };
    window.__THREE_DEVTOOLS__?.dispatchEvent(new CustomEvent('observe', { detail: scene }));
    fetch(o.model).then((r) => r.arrayBuffer()).then((b) => {
      const length = new DataView(b).getUint32(12, true);
      const json = JSON.parse(new TextDecoder().decode(new Uint8Array(b, 20, length)));
      const tail = new TextDecoder().decode(new Uint8Array(b, b.byteLength - 8));
      const mtoon = (isOutline) => ({ isMToonMaterial: true, isOutline, visible: true, outlineWidthFactor: 0.004,
        matcapFactor: { r: 1, g: 1, b: 1 }, parametricRimColorFactor: { r: 0.5, g: 0.5, b: 0.5 } });
      const materials = [mtoon(false), mtoon(true)];
      window.fakeVrm.models.push({ json, tail, stage: [o.stage.clientWidth, o.stage.clientHeight], materials });
      const model = { material: materials, traverse(f) { f(model); } };
      scene.children.push(model);
      const added = new Event('childadded');
      added.child = model;
      scene.dispatchEvent(added);
      if (!gone) o.ready();
    });
    const agent = o.stage.closest('.pane')?.dataset.agent;
    const emotion = (name) => window.fakeVrm.emotions.push({ agent, name, url: name ? o.emote(name) : null });
    return { state() {}, emotion, mouth() {}, dispose() { gone = true; canvas.remove(); } };
  },
};
";

/// A VRM with a rim matcap, as the agents' models have: a VRM 0.x material
/// with `_SphereAdd` and a VRM 1.0 one with `matcapTexture`, and a binary
/// chunk ending `BINDATA!`.
fn rimmed_vrm() -> Vec<u8> {
    let gltf = json!({
        "asset": {"version": "2.0"},
        "extensionsUsed": ["VRM"],
        "materials": [{"name": "Body", "extensions": {"VRMC_materials_mtoon": {"specVersion": "1.0", "matcapTexture": {"index": 1}}}}],
        "extensions": {"VRM": {"materialProperties": [{"name": "Body", "textureProperties": {"_MainTex": 0, "_SphereAdd": 1}}]}},
    });
    let mut json = gltf.to_string().into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let bin = b"some model data, BINDATA!";
    let mut bin = bin.to_vec();
    while !bin.len().is_multiple_of(4) {
        bin.insert(0, 0);
    }
    let len = |n: usize| u32::try_from(n).unwrap().to_le_bytes();
    let mut out = Vec::new();
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&len(12 + 8 + json.len() + 8 + bin.len()));
    out.extend_from_slice(&len(json.len()));
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&len(bin.len()));
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

/// The fake runtime's last model's materials: the surface's and the outline
/// pass's outline width, whether the outline pass is drawn, and the matcap's
/// and rim colour's red.
const OUTLINE: &str = "(([surface, pass]) => [surface.outlineWidthFactor, pass.outlineWidthFactor, pass.visible, \
                       surface.matcapFactor.r, surface.parametricRimColorFactor.r])(window.fakeVrm.models.at(-1).materials)";
const OUTLINE_ON: &str = "[0.004,0.004,true,1,0.5]";
const OUTLINE_OFF: &str = "[0,0,false,0,0]";

/// The bottom of `selector`'s box, less the top of the dots: how far the
/// character stops short of the dots (negative: over them).
fn short_of_dots(page: &mut Cdp, selector: &str) -> f64 {
    let gap = format!(
        "document.getElementById('dots').getBoundingClientRect().top - document.querySelector('{selector}').getBoundingClientRect().bottom"
    );
    text(page, &gap).as_f64().unwrap()
}

#[test]
fn each_character_fills_the_space_down_to_the_dots_and_has_no_rim() {
    let Some(exe) = browser::find_or_skip("each_character_fills_the_space_down_to_the_dots_and_has_no_rim") else { return };
    // ... and its outline shows only while the pointer or the focus is on it.
    let th = TestHome::new();
    // Claudia's pack (the tests' fake) and Shibu's VRM, with a rim matcap.
    let install = th.path().join("install").join("agents");
    std::fs::create_dir_all(install.join("shibu")).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character");
    portos_agent::character::install(&portos_agent::character::check(&fixture).unwrap(), &install.join("claudia")).unwrap();
    std::fs::write(install.join("shibu").join("model.vrm"), rimmed_vrm()).unwrap();
    let agents = Agents::new(Some(install));
    let state = json!({"boot": {"stage": "ready"}, "agents": agents.page_state(&th.home)});
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![("/vrm.js", "text/javascript", FAKE_VRM)],
        state: Some(state),
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();

    assert_character_sizes(&mut page, &server);

    assert_character_outline(&mut page);

    drop(page);
    drop(browser);
}

/// The last emote the fake runtime was told to play for `agent`, and its
/// definition as the runtime would fetch it.
fn last_emote(page: &mut Cdp, agent: &str) -> (String, Value) {
    let last = format!("window.fakeVrm.emotions.filter((e) => e.agent === '{agent}').at(-1)");
    let name = text(page, &format!("{last}?.name ?? null"));
    let definition = text(page, &format!("(async (e) => e?.url ? (await fetch(e.url)).json() : null)({last})"));
    (name.as_str().unwrap_or_default().to_owned(), definition)
}

#[test]
fn each_vrm_agent_rests_in_its_own_pose() {
    let Some(exe) = browser::find_or_skip("each_vrm_agent_rests_in_its_own_pose") else { return };
    let th = TestHome::new();
    let install = th.path().join("install").join("agents");
    for id in ["vita", "shibu", "shino"] {
        std::fs::create_dir_all(install.join(id)).unwrap();
        std::fs::write(install.join(id).join("model.vrm"), rimmed_vrm()).unwrap();
    }
    let agents = Agents::new(Some(install));
    let state = json!({"boot": {"stage": "ready"}, "agents": agents.page_state(&th.home)});
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![("/vrm.js", "text/javascript", FAKE_VRM)],
        state: Some(state),
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray);
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    let size = json!({"width": 520, "height": 720, "deviceScaleFactor": 1, "mobile": false});
    page.call("Emulation.setDeviceMetricsOverride", size).unwrap();
    // Motion, whatever the machine prefers (CI's runners ask for less).
    let motion = json!({"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]});
    page.call("Emulation.setEmulatedMedia", motion).unwrap();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();
    until(&mut page, "document.querySelectorAll('#dots button').length === 5", Duration::from_secs(30));

    assert_agent_poses(&mut page);

    drop(page);
    drop(browser);
}

fn assert_character_sizes(page: &mut Cdp, server: &Server) {
    // The setup window's size, and a narrow one.
    for (width, height) in [(520, 720), (380, 640)] {
        let size = json!({"width": width, "height": height, "deviceScaleFactor": 1, "mobile": false});
        page.call("Emulation.setDeviceMetricsOverride", size).unwrap();
        page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();
        until(page, "document.querySelectorAll('#dots button').length === 5", Duration::from_secs(30));

        // Claudia's box reaches the dots: no gap under her.
        text(page, "document.querySelectorAll('#dots button')[0].click()");
        until(page, "document.getElementById('stage').dataset.ready === 'claudia'", Duration::from_secs(30));
        let short = short_of_dots(page, ".pane[data-agent=claudia] .view");
        assert!((0.0..=10.0).contains(&short), "{width}x{height}: Claudia stops {short}px short of the dots");

        // So does Shibu's canvas, half as wide as tall (from the top of her
        // head to mid-thigh), faded at the bottom.
        text(page, "document.querySelectorAll('#dots button')[2].click()");
        until(page, "document.getElementById('stage').dataset.ready === 'shibu'", Duration::from_secs(30));
        let canvas = ".pane[data-agent=shibu] canvas";
        let short = short_of_dots(page, canvas);
        assert!((0.0..=10.0).contains(&short), "{width}x{height}: Shibu stops {short}px short of the dots");
        let shape =
            text(page, &format!("(({{width, height}}) => height / width)(document.querySelector('{canvas}').getBoundingClientRect())"));
        assert!((shape.as_f64().unwrap() - 2.0).abs() < 0.02, "{width}x{height}: Shibu's canvas is {shape} times as tall as wide");
        let mask = text(page, "getComputedStyle(document.querySelector('.pane[data-agent=shibu] .view')).maskImage");
        // A gradient down, from opaque to transparent.
        let down = mask.as_str().unwrap().split("linear-gradient(rgb(0, 0, 0) ").nth(1).unwrap_or_default();
        assert!(down.ends_with("rgba(0, 0, 0, 0))"), "{width}x{height}: no fade at the bottom: {mask}");
        // The runtime draws her at twice the size, shown at half: smooth edges.
        let stage =
            text(page, "window.fakeVrm.models.at(-1).stage[1] / document.querySelector('.pane[data-agent=shibu] .view').clientHeight");
        assert!((stage.as_f64().unwrap() - 2.0).abs() < 0.01, "{width}x{height}: drawn at {stage} times the size");
    }
}

fn assert_character_outline(page: &mut Cdp) {
    // The runtime got her model without its rim matcap, the rest kept.
    let model = text(page, "window.fakeVrm.models[0]");
    assert_eq!(model["json"]["extensions"]["VRM"]["materialProperties"][0]["textureProperties"], json!({"_MainTex": 0}));
    assert_eq!(model["json"]["materials"][0]["extensions"]["VRMC_materials_mtoon"], json!({"specVersion": "1.0"}));
    assert_eq!(model["tail"], "BINDATA!");

    // Her outline and rim are off until the pointer is over her, and fade in.
    assert_eq!(text(page, OUTLINE), json!([0, 0, false, 0, 0]), "no outline before the pointer is over her");
    let hi =
        text(page, "(({x, y, width, height}) => [x + width / 2, y + height / 2])(document.getElementById('hi').getBoundingClientRect())");
    let over = json!({"type": "mouseMoved", "x": hi[0], "y": hi[1]});
    let away = json!({"type": "mouseMoved", "x": -1, "y": -1});
    page.call("Input.dispatchMouseEvent", over.clone()).unwrap();
    until(page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_ON}'"), Duration::from_secs(5));
    page.call("Input.dispatchMouseEvent", away.clone()).unwrap();
    until(page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_OFF}'"), Duration::from_secs(5));
    // The keyboard focus on her shows it too.
    page.call("Input.dispatchKeyEvent", json!({"type": "keyDown", "key": "Shift", "windowsVirtualKeyCode": 16})).unwrap();
    page.call("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Shift", "windowsVirtualKeyCode": 16})).unwrap();
    text(page, "document.getElementById('hi').focus()");
    until(page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_ON}'"), Duration::from_secs(5));
    text(page, "document.getElementById('hi').blur()");
    until(page, &format!("JSON.stringify({OUTLINE}) === '{OUTLINE_OFF}'"), Duration::from_secs(5));
    // With reduced motion it comes and goes at once.
    page.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})).unwrap();
    page.call("Input.dispatchMouseEvent", over).unwrap();
    assert_eq!(text(page, &format!("JSON.stringify({OUTLINE})")), OUTLINE_ON);
    page.call("Input.dispatchMouseEvent", away).unwrap();
    assert_eq!(text(page, &format!("JSON.stringify({OUTLINE})")), OUTLINE_OFF);
}

fn assert_agent_poses(page: &mut Cdp) {
    // Each VRM agent, when its slide shows, is put in its own pose: a looping
    // emote that moves a little (a breath), its own bones.
    let mut poses: Vec<(String, Value)> = vec![];
    for (dot, id) in [(1, "vita"), (2, "shibu"), (3, "shino")] {
        text(page, &format!("document.querySelectorAll('#dots button')[{dot}].click()"));
        until(page, &format!("document.getElementById('stage').dataset.ready === '{id}'"), Duration::from_secs(30));
        let pane = format!("document.querySelector('.pane[data-agent={id}]').dataset.pose");
        until(page, &format!("({pane} || '').startsWith('pose_')"), Duration::from_secs(10));
        let (name, definition) = last_emote(page, id);
        assert_eq!(text(page, &pane), name, "{id}: its pane names the pose it is in");
        assert_eq!(definition["name"], name, "{id}");
        assert_eq!(definition["loop"], true, "{id}: {definition}");
        let keys = definition["keyframes"].as_array().unwrap();
        assert!(keys.len() >= 2 && keys[0]["bones"] != keys[1]["bones"], "{id}: the pose does not move: {definition}");
        assert!(keys[0]["bones"].get("rightUpperArm").is_some(), "{id}: the pose leaves the arms hanging: {definition}");
        poses.push((name, keys[0]["bones"].clone()));
    }
    for (i, (name, bones)) in poses.iter().enumerate() {
        for (other, other_bones) in &poses[i + 1..] {
            assert_ne!(name, other, "two agents share a pose");
            assert_ne!(bones, other_bones, "{name} and {other} stand the same");
        }
    }
    let (shino, shino_bones) = poses[2].clone();

    // A click plays a gesture, then she goes back to her pose.
    text(page, "document.getElementById('hi').click()");
    let gesture = text(page, "document.getElementById('carousel').dataset.emote");
    assert_eq!(last_emote(page, "shino").0, gesture.as_str().unwrap());
    let back = format!("window.fakeVrm.emotions.filter((e) => e.agent === 'shino').at(-1).name === '{shino}'");
    until(page, &back, Duration::from_secs(10));

    // With reduced motion she keeps her pose, held still: one frame, the
    // same at each end, which also holds the bones the pose leaves out.
    let reduce = json!({"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]});
    page.call("Emulation.setEmulatedMedia", reduce).unwrap();
    let held = format!("{shino}_still");
    until(page, &format!("document.querySelector('.pane[data-agent=shino]').dataset.pose === '{held}'"), Duration::from_secs(10));
    let (name, definition) = last_emote(page, "shino");
    assert_eq!(name, held);
    assert_eq!(definition["loop"], false, "{definition}");
    let keys = definition["keyframes"].as_array().unwrap();
    assert!(keys.iter().all(|k| k["bones"] == keys[0]["bones"]), "the held pose moves: {definition}");
    let bones = keys[0]["bones"].as_object().unwrap();
    for (bone, r) in shino_bones.as_object().unwrap() {
        assert_eq!(&bones[bone], r, "the held pose is not her pose: {bone}");
    }
    assert!(bones.contains_key("hips") && bones.contains_key("spine"), "the held pose lets her sway: {definition}");
}
