//! A read-only check of the controller client against Port OS Cloud with
//! this computer's link. It reads one endpoint and prints only its
//! remote-control bounds: no IDs, no tokens. It never sends a message.
//!
//! ```sh
//! PORTOS_CONTROLLER_LIVE=1 PORTOS_ENDPOINT=<endpoint id> [PORTOS_ROUTE=<route id>] \
//!   cargo test -p portos-cloud --test live_controller -- --ignored --nocapture
//! ```
//!
//! The link is the one in the Port OS home (`PORTOS_HOME`, or the default).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use portos_cloud::controller::BlockingController;
use portos_config::Home;
use portos_config::model::DeviceClientSection;
use serde_json::Value;

const BOUNDS: [&str; 7] = ["minVelocity", "maxVelocity", "minOmega", "maxOmega", "minDuration", "maxDuration", "durationIncrement"];

fn is_remote_control(interface: &Value) -> bool {
    interface["name"].as_str().is_some_and(|n| n == "remote-control" || n.ends_with("/remote-control"))
}

/// The remote-control configuration: the route's when `route` is given and
/// found, otherwise the endpoint's.
fn remote_control(endpoint: &Value, route: Option<&str>) -> Option<Value> {
    let from = |interfaces: &Value| interfaces.as_array()?.iter().find(|i| is_remote_control(i)).map(|i| i["configuration"].clone());
    let routes = endpoint["routes"].as_array().into_iter().flatten();
    let route_config = routes.filter(|r| route.is_none_or(|id| r["id"] == id)).find_map(|r| from(&r["interfaces"]));
    route_config.or_else(|| from(&endpoint["interfaces"])).filter(|c| !c.is_null())
}

#[test]
#[ignore = "talks to Port OS Cloud; set PORTOS_CONTROLLER_LIVE=1 and PORTOS_ENDPOINT"]
fn reads_the_remote_control_bounds() {
    if std::env::var("PORTOS_CONTROLLER_LIVE").as_deref() != Ok("1") {
        eprintln!("PORTOS_CONTROLLER_LIVE is not 1; skipped");
        return;
    }
    let endpoint_id = std::env::var("PORTOS_ENDPOINT").expect("PORTOS_ENDPOINT");
    let route = std::env::var("PORTOS_ROUTE").ok().filter(|r| !r.is_empty());
    let home = Home::resolve(None).unwrap();
    let controller = match BlockingController::from_link(&home, &DeviceClientSection::default()) {
        Ok(c) => c,
        Err(e) => panic!("{e}"),
    };
    let endpoint = match controller.endpoint(&endpoint_id) {
        Ok(e) => e,
        Err(e) => panic!("{e}"),
    };
    let config = remote_control(&endpoint, route.as_deref()).expect("the endpoint has no remote-control configuration");
    for key in BOUNDS {
        println!("{key}: {}", config.get(key).filter(|v| v.is_number()).map_or_else(|| "-".to_owned(), Value::to_string));
    }
}
