//! Camera sessions share the Roborock transport and audio decoder. Ring never starts a robot drive session.
use super::{Failure, RunArgs, Tab};
use portos_cloud::{
    FileGrantStore, GrantStore,
    controller::{BlockingController, ControllerError},
};
use serde_json::json;
use skydive_roborock::{
    Camera, CameraFrame, LocalSim, Motion, Robot, World,
    portos::{self, CameraOptions, EndpointMessenger, IdKind, Messenger, PortOsCamera, PortOsRig},
};
use skydive_rtc::{AudioChunk, UdpPath};
use std::net::ToSocketAddrs;
use std::sync::{Arc, mpsc};
use std::time::Duration;

pub(super) fn failure(e: impl Into<skydive_roborock::exit::Failure>) -> Failure {
    Failure(e.into().error)
}

fn cli_auth() -> Result<(BlockingController, Option<String>), Failure> {
    #[derive(serde::Deserialize)]
    struct Auth {
        access_token: String,
        api_base_url: String,
    }
    let output = std::process::Command::new("port")
        .args(["auth", "token", "--json"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| failure(ControllerError::NotLinked))?;
    let auth: Auth = serde_json::from_slice(&output.stdout).map_err(|_| failure(ControllerError::NotLinked))?;
    if !output.status.success()
        || auth.api_base_url.trim_end_matches('/') != portos_config::model::DEFAULT_API_URL
        || auth.access_token.is_empty()
    {
        return Err(failure(ControllerError::NotLinked));
    }
    BlockingController::from_port_token(auth.access_token).map_err(failure)
}

fn messenger(id: &str, robot: bool) -> Result<(Arc<EndpointMessenger>, portos::RemoteControl), Failure> {
    let defaults = skydive_roborock::Bounds::default().into();
    let home = portos_config::Home::resolve(None).map_err(|e| Failure::failed(e.message))?;
    let config = if home.config_file().exists() {
        portos_config::load_config(&home).map_err(Failure::failed)?.device_client
    } else {
        portos_config::model::DeviceClientSection::default()
    };
    let (controller, principal) = match BlockingController::from_link(&home, &config) {
        Ok(controller) => (controller, FileGrantStore::new(&home).load().ok().flatten().and_then(|g| g.principal())),
        Err(ControllerError::NotLinked) => cli_auth()?,
        Err(e) => return Err(failure(e)),
    };
    let endpoint = portos::full_id(id, IdKind::Endpoint, principal.as_deref()).map_err(|_| Failure::usage("invalid Port OS endpoint"))?;
    let endpoint = Arc::new(EndpointMessenger::new(controller, endpoint, None));
    let bounds = if robot {
        endpoint.read_remote_control().map_err(failure)?.ok_or_else(|| Failure::usage("endpoint has no drive controls"))?
    } else {
        defaults
    };
    Ok((endpoint, bounds))
}

pub enum Device {
    Local,
    Sim(Arc<LocalSim>),
    Ring(Arc<PortOsCamera>),
    TestHead(super::ring::Scene),
    Robot(PortOsRig),
    Lights(Arc<dyn Messenger>),
}

fn camera_path() -> Result<Box<dyn skydive_rtc::PacketPath>, Failure> {
    let addr = skydive_rtc::stun::default_route_addr().ok_or_else(|| Failure::failed("no camera network route"))?;
    let servers: Vec<_> =
        skydive_roborock::config::DEFAULT_STUN.to_socket_addrs().into_iter().flatten().filter(std::net::SocketAddr::is_ipv4).collect();
    UdpPath::bind_with_stun(addr, &servers, Duration::from_secs(2))
        .map(|p| Box::new(p) as Box<dyn skydive_rtc::PacketPath>)
        .map_err(|e| Failure::failed(e.to_string()))
}

/// A Ring camera's shared live view for `seconds`, to watch only: it takes no speaker and moves nothing.
pub fn watch(id: &str, seconds: u32) -> Result<PortOsCamera, Failure> {
    let (service, _) = messenger(id, false)?;
    let opts = CameraOptions { session_secs: seconds, session: portos::CameraSession::Shared, ..CameraOptions::default() };
    PortOsCamera::open_with_speaker(service, camera_path()?, &opts, false).map_err(failure)
}

#[cfg(test)]
pub(super) fn stationary_robot(id: &str) -> Result<Device, Failure> {
    let (service, _) = messenger(id, false)?;
    PortOsRig::start_stationary(service, camera_path()?, &CameraOptions::default()).map(Device::Robot).map_err(failure)
}

impl Device {
    pub fn open(tab: Tab, args: &RunArgs, head: &mut super::ring::Head) -> Result<Self, Failure> {
        let Some(id) = args.endpoint_id.as_deref() else {
            if args.simulate && tab == Tab::RingCamera {
                return Ok(Self::TestHead(super::ring::Scene::new()));
            }
            if args.simulate && tab == Tab::Roborock {
                let sim = LocalSim::start(World::demo(), skydive_roborock::Bounds::default());
                sim.start_session().map_err(failure)?;
                return Ok(Self::Sim(sim));
            }
            return Ok(Self::Local);
        };
        let (service, rc) = messenger(id, tab == Tab::Roborock)?;
        if tab == Tab::Lights {
            return Ok(Self::Lights(service));
        }
        let mut opts = CameraOptions::default();
        if tab == Tab::RingCamera {
            opts.session = portos::CameraSession::Shared;
        }
        match tab {
            Tab::RingCamera => {
                head.controls = service.camera_controls().map_err(failure)?;
                head.check_controls()?;
                let result = match PortOsCamera::open(service.clone(), camera_path()?, &opts) {
                    Err(skydive_roborock::RobotError::SoundBusy) => {
                        eprintln!("Ring speaker in use, requesting receive-only audio");
                        PortOsCamera::open_with_speaker(service, camera_path()?, &opts, false)
                    }
                    other => other,
                };
                result.map(Arc::new).map(Self::Ring).map_err(failure)
            }
            Tab::Roborock => PortOsRig::start(service, rc, camera_path()?, &opts).map(Self::Robot).map_err(failure),
            _ => Err(Failure::usage("select a device")),
        }
    }
    pub fn camera(&self) -> Option<&Arc<PortOsCamera>> {
        match self {
            Self::Ring(c) => Some(c),
            Self::Robot(r) => Some(&r.camera),
            _ => None,
        }
    }
    pub fn audio(&self) -> Option<mpsc::Receiver<AudioChunk>> {
        self.camera().map(|c| c.rtc().microphone())
    }
    pub fn frame(&self) -> Option<CameraFrame> {
        match self {
            Self::Ring(c) => c.latest(),
            Self::TestHead(s) => Some(s.frame()),
            Self::Robot(r) => r.camera.latest(),
            Self::Sim(s) => s.latest(),
            _ => None,
        }
    }
    pub fn drive(&self, index: usize, seq: u64) -> Result<(), Failure> {
        let robot: &dyn Robot = match self {
            Self::Robot(r) => r.robot.as_ref(),
            Self::Sim(s) => s.as_ref(),
            _ => return Err(Failure::usage("no camera")),
        };
        if index == 4 {
            return robot.stop().map_err(failure);
        }
        robot.send_move(seq, skydive_roborock::step(Motion::ALL[index], &robot.step_bounds())).map_err(failure)
    }
    pub fn light(&self, index: usize) -> Result<(), Failure> {
        let Self::Lights(service) = self else { return Ok(()) };
        let (interface, message, payload) = match index {
            0 => ("power", "turn-on", json!({})),
            1 => ("power", "turn-off", json!({})),
            _ => ("brightness", "set-brightness", json!({"brightness":(index-1)*25})),
        };
        service.send(interface, message, payload, Duration::from_secs(15)).map(drop).map_err(failure)
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        if let Self::Sim(s) = self {
            s.shutdown();
        }
    }
}
