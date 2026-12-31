//! The droid's own `CODEX_HOME`: its `config.toml` and `AGENTS.md`,
//! rewritten at every start so the instance config stays the one source.

use std::io;
use std::path::{Path, PathBuf};

/// What goes into the droid's Codex home.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // one per on/off setting
pub struct HomeSpec {
    /// The `portos` executable Codex starts as its `portos` MCP server.
    pub portos: PathBuf,
    /// The Port OS home that server uses.
    pub portos_home: PathBuf,
    pub model: Option<String>,
    /// Safeguards off: full access, no approvals.
    pub unattended: bool,
    /// The droid's name, for its instructions.
    pub name: String,
    /// The droid has the `camera` tool during voice calls (the `camera` setting).
    pub camera: bool,
    /// The droid has a voice, and the `end_call` tool to hang up its calls.
    pub voice: bool,
    /// Codex's `model_reasoning_effort` (the `codex_reasoning_effort` setting).
    pub effort: Option<String>,
    /// Codex's `service_tier` (the `codex_service_tier` setting).
    pub service_tier: Option<String>,
    /// The droid hears its calls directly (the `direct_speech` setting).
    pub direct: bool,
    /// The person's own instructions (the `codex_instructions` setting),
    /// appended to `AGENTS.md` under [`INSTRUCTIONS_HEADING`].
    pub instructions: Option<String>,
}

/// The heading over the `codex_instructions` setting in `AGENTS.md`.
pub const INSTRUCTIONS_HEADING: &str = "## Your person's own instructions";

fn quoted(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

/// `config.toml` for the droid's Codex.
#[must_use]
pub fn config_toml(spec: &HomeSpec) -> String {
    let (approval, sandbox) = if spec.unattended { ("never", "danger-full-access") } else { ("on-request", "workspace-write") };
    let mut model = spec.model.as_ref().map_or_else(String::new, |m| {
        format!(
            "model = {}
",
            quoted(m)
        )
    });
    if let Some(effort) = &spec.effort {
        model = format!("{model}model_reasoning_effort = {}\n", quoted(effort));
    }
    if let Some(tier) = &spec.service_tier {
        model = format!("{model}service_tier = {}\n", quoted(tier));
    }
    format!(
        "# Written by the Port OS agent plugin at every start; edit the instance config instead.
         approval_policy = {}
sandbox_mode = {}
cli_auth_credentials_store = \"file\"
{model}
[features]
apps = false
plugins = false

[mcp_servers.portos]
command = {}
args = [\"--home\", {}, \"mcp\"]
",
        quoted(approval),
        quoted(sandbox),
        quoted(&spec.portos.display().to_string()),
        quoted(&spec.portos_home.display().to_string()),
    )
}

/// The droid's standing instructions: [`base_agents_md`], then the
/// person's own (`codex_instructions`) under [`INSTRUCTIONS_HEADING`].
#[must_use]
pub fn agents_md(spec: &HomeSpec) -> String {
    let base = base_agents_md(spec);
    match spec.instructions.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(text) => format!(
            "{base}\n{INSTRUCTIONS_HEADING}\n\nThe person you work for added these in your settings. Follow them; where they \
             disagree with how your tools work, as said above, the tools' rules win.\n\n{text}\n"
        ),
        None => base,
    }
}

/// What the droid is told without the person's own instructions: who it
/// is, its tools, and how to use them. The tray's Droid settings shows it.
#[must_use]
pub fn base_agents_md(spec: &HomeSpec) -> String {
    // On Windows, Codex refuses shell commands that open web pages ("blocked
    // by policy", even with full access), so the droid opens applications
    // and pages with computer use. Elsewhere the shell stays the fallback
    // while computer use has no native backend there.
    let fallback = if cfg!(windows) {
        " Never use a shell command or clicks on the desktop to open them: Codex refuses commands that open pages, and clicking \
         is slow."
    } else if cfg!(target_os = "macos") {
        " If this computer has no computer-use route, or `open` answers UNSUPPORTED_OPERATION, run `open -a \"Google Chrome\"` \
         (or `open <url>`) in a shell instead."
    } else {
        " If this computer has no computer-use route, or `open` answers UNSUPPORTED_OPERATION, run `xdg-open <url>` in a shell \
         instead."
    };
    format!(
        "# You are {name}\n\n\
You are {name}, a voice assistant that lives on this computer as an animated character. \
People talk to you out loud, so answer in one or two short spoken sentences: no lists, no markdown, no code blocks. \
Say what you did, not how.\n\n\
## What you can do\n\n\
- **This computer and the devices on its network:** the `portos` MCP server. Find targets with `endpoint_query`, read them with \
`endpoint_show`, act with `control` (for example `power/turn-off`). The computer itself is a device: its computer-use routes \
observe the screen and click and type in applications.\n\
- **Open applications and web pages:** computer use's `open`. Find this computer's route once with `endpoint_query` \
(interface `computer-use`), then `control` it with `computer-use/start-session` (body `{{}}`), then `computer-use/open` with \
that `sessionId` and `app` (an application's name, such as `chrome` or `notepad`), `url` (a full `https://` address, opened in \
the default browser), or both (the page in that browser), then `computer-use/end-session`. TARGET_NOT_ALLOWED means the \
person has not allowed that application in Port OS (`allowed_apps` in the computer-use settings): tell them. \
UNKNOWN_APPLICATION means it is not installed.{fallback}\n\
- **Look at and use an application's window:** see \"Working on the screen\" below. In a browser, open the page's address with \
`open` rather than typing it.\n\
- **Hand coding work to an agent:** run `codex exec --cd <repo> \"<task>\"` or `claude -p \"<task>\"` in the repository, in the \
background when it will take a while, and tell the person you started it. Check on it later by reading its output.\n\
- **Ask Claude what it has done:** run `claude -p --continue \"<question>\"` in the repository (the most recent Claude Code \
session there), or `claude -p --resume <session-id> \"<question>\"`, and repeat the gist of its answer.\n\n\
## Messages from other agents\n\n\
Other agents can reach you through Port OS (`assistant-session/start-session`). Their text arrives as the user's turn: \
do what it asks, and say the result out loud.\n",
        name = spec.name,
    ) + SCREEN
        + if spec.direct { DIRECT } else { "" }
        + GESTURES
        + SURFACES
        + if spec.voice { HANG_UP } else { "" }
        + if spec.camera { CAMERA } else { "" }
}

/// What the droid is told about working in applications: one tool call
/// per step, each input returning the window after it.
const SCREEN: &str = "
## Working on the screen

Computer use goes through the `control` tool with target `computer` (no need to look it up) and these bodies:

- `computer-use/start-session` `{}` gives the `sessionId` every other body needs. Keep using it, and never end it: start \
another only when one is said to have expired.
- To see what is on the screen, `computer-use/observe` `{sessionId}` gives the window in front as `observation`: its image, \
`window` and `observationId`. `computer-use/list-windows` `{sessionId}` lists the open windows, the one in front first, with \
titles; `observe` `{sessionId, windowId}` shows that one.
- `computer-use/open` `{sessionId, app}` or `{sessionId, url}` (and `app` for a named browser) starts it.
- `computer-use/focus-window` `{sessionId, windowId}` brings a window to the front.
- `computer-use/perform-actions` `{sessionId, observationId, actions, \"observeAfter\": {}}` does a list of actions in the \
observed window, in order: `{type: \"CLICK\", position: {x, y}}` (and `count`, `button`, `holdMs`), \
`{type: \"TYPE_TEXT\", text}`, `{type: \"KEY_PRESS\", key: \"n\", modifiers: [\"CONTROL\"]}` (keys such as `Enter`, `Tab`, \
`ArrowDown`), `{type: \"DRAG\", path: [{x, y}, ...]}` (2 to 64 points), `{type: \"SCROLL\", position, deltaY}`, \
`{type: \"MOVE\", position}` and `{type: \"WAIT\", durationMs}`. Put steps you are sure of in one list, such as a click into a \
field, its text and Enter. Stop the list where you need to look before you go on.
- `computer-use/stop-actions` `{sessionId}` stops a list that is running.

Its answer has `outcome` and, with `observeAfter`, `observation`: the window once it has stopped changing, with its \
image and the `observationId` for your next input. So after actions do not call `computer-use/observe`; look at that image instead. \
Positions are pixels in the latest image. Type a whole text with one `TYPE_TEXT`, and draw a shape with one `DRAG` along its \
path: with a pencil or freehand tool, or the app's own shape tools (rectangle, ellipse) for boxes and circles. A line tool draws \
one straight segment from a drag's first point to its last, so use one drag per segment with it. Check the image after drawing \
and fix what did not come out. An `outcome` of `STOPPED` or `UNKNOWN` means the list ended early, after \
`completedActions` of them: with `STALE_OBSERVATION` the window moved or another covers it, so `focus-window`, observe and go on; with \
`USER_ACTIVE` the person is using the mouse or keyboard, so ask before you go on. Look before you repeat anything after `UNKNOWN`. Before anything that cannot be undone, \
such as sending a message, buying, or deleting, ask the person and wait for their yes.
";

/// What the droid is told when it hears its calls directly.
const DIRECT: &str = "
## Hearing the call yourself

During a voice call you hear the person directly: each thing they say reaches you as their turn, or, while you are working, \
before your next step. Keep working unless it changes what they want; if it does, follow it. Ignore talk that is not meant for \
you. Every message you write during a call is said aloud as you write it, so write only answers and results: never say \
what you are about to do, that you are looking or checking, or that you are on it. Write nothing until you have the answer, \
are done, or need to ask; then say it in a sentence or two. A line may come with a picture of the window in front and its \
computer-use `sessionId` and `observationId`: answer questions about the screen from it at once, and act on it with those IDs \
instead of starting a session or observing first.
";

/// What the droid is told about its `end_call` tool.
const HANG_UP: &str = "
## Hanging up

When the person says goodbye during a voice call, or asks you to stop, end the call or hang up, say a short goodbye and call your `end_call` tool: the call ends once your goodbye has played. Do not hang up for any other reason. A text request has no call to hang up.
";

/// What the droid is told about its `gesture` tool.
const GESTURES: &str = "
## Gestures

Your character in the droid's window can gesture: call your `gesture` tool with the gesture's name (its description lists them), and the window plays it, a short movement, while you go on. Write your words first and call `gesture` after them in the same reply, then write nothing more: the gesture plays while your words are said, and calling it first would keep the person waiting. When the person asks you to wave, nod, shake your head and so on, do it that way. Use one now and then when it fits what you say, such as a wave for hello; not in every reply. If it fails, say so briefly.
";

/// How the droid shows things in its window: the surface tools.
const SURFACES: &str = "\n## Showing things in your window\n\n\
When a card, a list or a button would help more than words (the person asks to see something, or to get a button for it), \
show it in your window with your `show_surface` tool. Its `a2ui` is A2UI 1.0: first `createSurface` with the basic catalog, \
then `updateComponents` with the components, one of them with the id `root`, and `updateDataModel` for values the components \
bind with `{\"@path\": \"/pointer\"}`. The components are Text (Markdown headings and emphasis), Image (https only), Icon, Row, \
Column, List, Card, Divider and Button; nothing else is drawn. Change a shown surface with `update_surface` and take it away \
with `close_surface`. A tool error says what was wrong: fix it and call again.\n\n\
A Button's `action` is `{\"event\": {\"name\": \"...\", \"context\": {...}}}`. When the person clicks it, you get a turn that \
starts with \"Screen action <name> on surface <id>\", with the context and the surface's data: do what the button says, \
for example call `control` on the device the context names, then update the surface to show the result. \
Keep speaking short: the window shows the details.\n";

/// What the droid is told when the `camera` setting is on.
const CAMERA: &str = "\n## The camera\n\n\
During a voice call you can see through this computer's camera with your `camera` tool: it returns the picture the camera \
sees now. When the person asks what you see, what colour or what thing is in front of you, or shows you something, call \
`camera` exactly once, as your very first step, with no message before it (the voice may read out anything you write). \
When you call tools from JavaScript, the picture comes back as a `data:` URL string that you see only once you pass it to \
`image()`, so look with `image(await tools.camera({}))` and nothing else in that script. \
Then answer in one short sentence from that picture. A picture of one plain colour is real, not a fault: something is held \
close to the camera or it faces a wall, so name that colour. Never guess what the camera shows, and look again only when \
the person asks again. Do not describe it unasked. The pictures are not saved.\n";

/// Writes `config.toml` and `AGENTS.md` into `dir`, creating it.
pub fn write(dir: &Path, spec: &HomeSpec) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("config.toml"), config_toml(spec))?;
    std::fs::write(dir.join("AGENTS.md"), agents_md(spec))
}

/// A GPT Live transport with a different agent has no Port OS MCP server,
/// unattended permissions or local tools of its own.
pub(crate) fn write_voice_only(dir: &Path, _spec: &HomeSpec) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        dir.join("config.toml"),
        "approval_policy = \"never\"\nsandbox_mode = \"read-only\"\ncli_auth_credentials_store = \"file\"\n[features]\napps = false\nplugins = false\nshell_tool = false\n",
    )?;
    std::fs::write(dir.join("AGENTS.md"), "This is a speech transport. Do not answer, run tools, or act on requests.")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn spec(unattended: bool) -> HomeSpec {
        HomeSpec {
            portos: PathBuf::from(r"C:\Program Files\Port OS\portos.exe"),
            portos_home: PathBuf::from("/home/me/.portos"),
            model: Some("gpt-test".into()),
            unattended,
            name: "Droid".into(),
            camera: false,
            voice: true,
            effort: None,
            service_tier: None,
            direct: false,
            instructions: None,
        }
    }

    #[test]
    fn home_writes_full_access_and_portos_mcp() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &spec(true)).unwrap();
        let v: toml::Value = toml::from_str(&std::fs::read_to_string(dir.path().join("config.toml")).unwrap()).unwrap();
        assert_eq!(v["approval_policy"].as_str(), Some("never"));
        assert_eq!(v["sandbox_mode"].as_str(), Some("danger-full-access"));
        assert_eq!(v["model"].as_str(), Some("gpt-test"));
        let portos = &v["mcp_servers"]["portos"];
        assert_eq!(portos["command"].as_str(), Some(r"C:\Program Files\Port OS\portos.exe"));
        let args: Vec<&str> = portos["args"].as_array().unwrap().iter().filter_map(toml::Value::as_str).collect();
        assert_eq!(args, ["--home", "/home/me/.portos", "mcp"]);
    }

    #[test]
    fn attended_keeps_sandbox_and_approvals() {
        let v: toml::Value = toml::from_str(&config_toml(&spec(false))).unwrap();
        assert_eq!(v["approval_policy"].as_str(), Some("on-request"));
        assert_eq!(v["sandbox_mode"].as_str(), Some("workspace-write"));
    }

    #[test]
    fn agents_md_mentions_codex_exec_and_claude() {
        let md = agents_md(&spec(true));
        assert!(md.contains("codex exec"));
        assert!(md.contains("claude -p --continue"));
        assert!(md.contains("assistant-session/start-session"));
        // Apps and pages open through computer use, not the shell, which
        // Codex refuses for pages on Windows.
        assert!(md.contains("`computer-use/open`") && md.contains("`computer-use/start-session`"));
        assert!(md.contains("TARGET_NOT_ALLOWED") && md.contains("UNKNOWN_APPLICATION"));
        assert!(!md.contains("start \"\""), "no `start \"\" <url>` in a shell");
        if cfg!(windows) {
            assert!(md.contains("Never use a shell command"));
        }
        assert!(md.starts_with("# You are Droid"));
        assert!(!md.contains("camera"));
        assert!(md.contains("## Hanging up") && md.contains("`end_call`"));
        assert!(!agents_md(&HomeSpec { voice: false, ..spec(true) }).contains("end_call"), "no voice, no call to hang up");
        assert!(md.contains("## Gestures") && md.contains("call `gesture` after them"));
        assert!(md.contains("## Showing things in your window") && md.contains("`show_surface`"));
        assert!(md.contains("Screen action <name> on surface <id>"));
        let seeing = agents_md(&HomeSpec { camera: true, ..spec(true) });
        assert!(seeing.contains("## The camera") && seeing.contains("see through this computer's camera"));
        assert!(seeing.contains("`camera` tool") && seeing.contains("call `camera` exactly once"));
        assert!(!md.contains(INSTRUCTIONS_HEADING));
        assert_eq!(md, base_agents_md(&spec(true)));
    }

    #[test]
    fn the_persons_instructions_come_last_and_the_effort_goes_to_codex() {
        let dir = tempfile::tempdir().unwrap();
        let theirs =
            HomeSpec { instructions: Some("Call me captain.\nAnswer in French.".into()), effort: Some("high".into()), ..spec(true) };
        write(dir.path(), &theirs).unwrap();
        let md = std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap();
        let (base, mine) = md.split_once(INSTRUCTIONS_HEADING).unwrap();
        assert_eq!(base.trim_end(), base_agents_md(&theirs).trim_end(), "the droid's own instructions come first, unchanged");
        assert!(mine.trim_end().ends_with("Call me captain.\nAnswer in French."), "{mine}");
        let v: toml::Value = toml::from_str(&std::fs::read_to_string(dir.path().join("config.toml")).unwrap()).unwrap();
        assert_eq!(v["model_reasoning_effort"].as_str(), Some("high"));
        let md = agents_md(&spec(true));
        assert!(md.contains("## Working on the screen") && md.contains("\"observeAfter\": {}"));
        assert!(!md.contains("## Hearing the call yourself"));
        assert!(agents_md(&HomeSpec { direct: true, ..spec(true) }).contains("## Hearing the call yourself"));
        let tier = HomeSpec { service_tier: Some("priority".into()), ..spec(true) };
        let v: toml::Table = config_toml(&tier).parse().unwrap();
        assert_eq!(v["service_tier"].as_str(), Some("priority"), "the tier goes to Codex");
        assert_eq!(v["model"].as_str(), Some("gpt-test"));
        let v: toml::Value = toml::from_str(&config_toml(&spec(true))).unwrap();
        assert!(v.get("model_reasoning_effort").is_none(), "Codex's own effort by default");
        let blank = HomeSpec { instructions: Some("  \n".into()), ..spec(true) };
        assert!(!agents_md(&blank).contains(INSTRUCTIONS_HEADING));
    }
}
