//! What the agent of a saved session is told: the texts it starts with, and the file its Me tab changes for
//! the next start.
use super::{Failure, RunArgs, io_failure};
use droid_apps::files;
use droid_apps::me::{Effort, Profile, Running};
use std::io;
use std::path::Path;

/// In the session's folder of saved application data.
const FILE: &str = "me.json";
/// How the panel works.
const GUIDE: &str = "Use the active panel and its bottom tabs. Save image stores the panel for Notes. \
    On Ring, a tap moves one step. For a smooth horizontal pan or sweep, click Sweep L 2s or Sweep R 2s once. \
    For a sustained hold, hold the matching arrow key for the requested duration, then release. STOP interrupts. \
    Watch for completion before another turn. \
    MIDI has drum pads, sounds, keys and a pattern of 16 steps: click a pad, then the steps it plays at, then PLAY. For a melody click REC, \
    then type A W S E D F T G Y H U J K. The music ends when you open another tab. Me has your name, your instructions, how you behave and how hard you think, \
    from your next session on. Change something there only when a person clearly asks you to, and then say what you changed.";
/// For a Ring camera run with its own `--instructions`, which take the place of the guide.
const RING_GUIDE: &str = "\nRing controls when asked to move: tap to step, click Sweep L 2s or Sweep R 2s once to pan, or hold an arrow \
    key and release to stop. Wait for completion. Never repeat an uncertain turn.";
/// How the agent behaves until it is told otherwise.
const BEHAVIOR: &str = "Only operate devices or record when requested. Use Happy, Sad or Curious for expressions.";
/// Told last, whatever else was written.
const ALWAYS: &str = "When a person says stop, stop at once and let go of everything. Never repeat uncertain moves.";

/// What was saved for this session, or the defaults.
pub fn open(dir: &Path) -> io::Result<Profile> {
    match std::fs::read(dir.join(FILE)) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Profile::default()),
        Err(e) => Err(e),
    }
}

pub fn save(dir: &Path, profile: &Profile) -> io::Result<()> {
    files::write(&dir.join(FILE), &serde_json::to_vec(profile)?)
}

/// What a session runs with that starts from `profile`.
pub fn running(profile: Profile) -> Running {
    Running { profile, device: GUIDE.into(), behavior: BEHAVIOR.into(), always: ALWAYS.into() }
}

/// The same with what the command line says, which counts for this run only.
pub fn started(mut running: Running, args: &RunArgs) -> Result<Running, Failure> {
    if let Some(mut own) = crate::own_instructions(args)? {
        if args.application == Some(super::Tab::RingCamera) {
            own.push_str(RING_GUIDE);
        }
        running.device = own;
        // The built-in behavior is not told in this run. It is still there for the next.
        running.profile.behavior.get_or_insert_default();
    }
    if let Some(effort) = args.effort {
        running.profile.effort = Effort::named(effort.as_str());
    }
    Ok(running)
}

/// All of it as one text for the model.
pub fn told(running: &Running) -> String {
    let behavior = running.profile.behavior.as_deref().unwrap_or(&running.behavior);
    let mut text = running.device.clone();
    if !behavior.is_empty() {
        text.push_str("\n\n");
        text.push_str(behavior);
    }
    text.push_str(&running.profile.told());
    text.push_str("\n\n");
    text.push_str(&running.always);
    text
}

/// The effort the model is asked for: that of the command line, or else the saved one.
pub fn effort(args: &RunArgs, running: &Running) -> Option<skydive::Effort> {
    let saved = || running.profile.effort.and_then(|e| skydive::Effort::ALL.into_iter().find(|s| s.as_str() == e.as_str()));
    args.effort.or_else(saved)
}

impl super::Memory {
    /// Saves `profile` for the next start.
    pub fn save_profile(&mut self, profile: Profile) -> Result<(), Failure> {
        save(&self.dir, &profile).map_err(io_failure)?;
        self.profile = profile;
        Ok(())
    }
}
