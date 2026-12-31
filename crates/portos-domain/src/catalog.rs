//! The canonical attributes of each capability interface, as the Port OS
//! catalog (`api/ci` in the Port OS backend) defines them, all version 1.0.
//!
//! Plugins report attributes by bare name (`volume`). The same name can
//! belong to several interfaces (`measured-value`), so an attribute is
//! placed among the interfaces of the route that reports it: see
//! [`interface_of`].
//!
//! Regenerate the table from a backend checkout when the catalog gains
//! attributes: every `api/ci/<interface>/1.0/attributes/*.yaml`, as
//! `("<interface>", "<x-name>")`, sorted.

use crate::CAPABILITY_PREFIX;

/// `(interface, attribute)`, sorted by interface then attribute.
pub const ATTRIBUTES: &[(&str, &str)] = &[
    ("air-quality-sensor", "air-quality-index"),
    ("alarm", "alarm-state"),
    ("application-launcher", "application-list"),
    ("application-launcher", "current-application"),
    ("assistant-session", "origin"),
    ("assistant-session", "session-id"),
    ("assistant-session", "state"),
    ("barrier-control", "barrier-position"),
    ("barrier-control", "barrier-state"),
    ("battery", "battery"),
    ("brightness", "brightness"),
    ("camera", "motion-detection-enabled"),
    ("carbon-dioxide-concentration-sensor", "max-measured-value"),
    ("carbon-dioxide-concentration-sensor", "measured-value"),
    ("carbon-dioxide-concentration-sensor", "min-measured-value"),
    ("carbon-monoxide-concentration-sensor", "max-measured-value"),
    ("carbon-monoxide-concentration-sensor", "measured-value"),
    ("carbon-monoxide-concentration-sensor", "min-measured-value"),
    ("channel", "channel"),
    ("cleaning-mode", "cleaning-mode"),
    ("cleaning-mode", "suction-level"),
    ("cleaning-mode", "water-flow"),
    ("color", "color"),
    ("color-temperature", "color-temperature-in-kelvin"),
    ("color-temperature", "relative-color-temperature"),
    ("computer-use", "readiness"),
    ("connectivity", "network-throughput"),
    ("connectivity", "radio-diagnostics"),
    ("connectivity", "reachability"),
    ("contact-sensor", "detection-state"),
    ("cooktop", "operational-state"),
    ("dishwasher", "operational-state"),
    ("electrical-conductivity-sensor", "measured-value"),
    ("equalizer", "bands"),
    ("equalizer", "mode"),
    ("event-detection-sensor", "human-presence-detection-state"),
    ("extractor-hood", "fan-speed"),
    ("fan-control", "fan-mode"),
    ("fan-control", "fan-speed"),
    ("flow-sensor", "measured-value"),
    ("formaldehyde-concentration-sensor", "measured-value"),
    ("humidity-sensor", "relative-humidity"),
    ("input", "input"),
    ("laundry-dryer", "operational-state"),
    ("laundry-washer", "operational-state"),
    ("leaf-wetness-sensor", "measured-value"),
    ("light-sensor", "illuminance"),
    ("location", "geolocation"),
    ("location-tracker", "locator-signal"),
    ("lock", "lock-state"),
    ("media-player", "clip-status"),
    ("media-player", "current-content"),
    ("media-player", "now-playing"),
    ("media-player", "playback-speed"),
    ("media-player", "playback-state"),
    ("microwave-oven", "operational-state"),
    ("motion-sensor", "detection-state"),
    ("nitrogen-dioxide-concentration-sensor", "measured-value"),
    ("oven", "mode"),
    ("oven", "operational-state"),
    ("oven", "target-temperature"),
    ("oven", "temperature"),
    ("ozone-concentration-sensor", "measured-value"),
    ("percentage", "percentage"),
    ("pet-feeder", "call-repetitions"),
    ("pet-feeder", "feed-state"),
    ("pet-feeder", "food-level"),
    ("pet-feeder", "food-weight"),
    ("pet-feeder", "last-feed"),
    ("pet-feeder", "slow-feed"),
    ("ph-sensor", "measured-value"),
    ("pm10-concentration-sensor", "measured-value"),
    ("pm2-5-concentration-sensor", "measured-value"),
    ("power", "power"),
    ("power-level", "power-level"),
    ("pressure-sensor", "measured-value"),
    ("printer", "printer-state"),
    ("printer", "supplies"),
    ("pump-configuration-and-control", "capacity"),
    ("pump-configuration-and-control", "pump-mode"),
    ("pump-configuration-and-control", "pump-status"),
    ("refrigerator", "temperature"),
    ("remote-control", "session"),
    ("robotic-vacuum-cleaner", "cleaning-mode"),
    ("robotic-vacuum-cleaner", "operational-state"),
    ("scene", "active-scene"),
    ("scene", "available-scenes"),
    ("security-panel", "arm-state"),
    ("security-panel", "burglary-alarm"),
    ("security-panel", "carbon-monoxide-alarm"),
    ("security-panel", "delay-state"),
    ("security-panel", "fire-alarm"),
    ("security-panel", "siren-state"),
    ("security-panel", "water-alarm"),
    ("security-pin", "pin-records"),
    ("security-pin", "pin-support"),
    ("smoke-co-alarm", "alarm-state"),
    ("soil-moisture-sensor", "measured-value"),
    ("spatial", "active"),
    ("spatial", "geometry"),
    ("spatial", "pose"),
    ("spatial", "position"),
    ("speaker", "muted"),
    ("speaker", "volume"),
    ("temperature-sensor", "operation-mode"),
    ("temperature-sensor", "temperature"),
    ("thermostat", "lower-setpoint"),
    ("thermostat", "target-setpoint"),
    ("thermostat", "thermostat-mode"),
    ("thermostat", "upper-setpoint"),
    ("water-heater", "mode"),
    ("water-heater", "temperature-setpoint"),
    ("water-leak-sensor", "detection-state"),
    ("wind-speed-sensor", "measured-value"),
    ("window", "lock-state"),
    ("window", "window-state"),
    ("window-covering", "position"),
];

/// The canonical attributes of `interface` (a bare name such as `speaker`
/// or a full namespace).
pub fn attributes_of(interface: &str) -> impl Iterator<Item = &'static str> + '_ {
    let bare = interface.strip_prefix(CAPABILITY_PREFIX).unwrap_or(interface);
    ATTRIBUTES.iter().filter(move |(i, _)| *i == bare).map(|(_, a)| *a)
}

/// The interface, among a route's `interfaces` (full namespaces or bare
/// names), that an attribute the route reports belongs to, as a bare
/// interface name. `name` is a bare attribute (`volume`) or qualified
/// (`speaker/volume`). `None` when the route has no interface with that
/// canonical attribute, or (for a bare name) several do.
#[must_use]
pub fn interface_of<'a>(interfaces: impl IntoIterator<Item = &'a str>, name: &str) -> Option<&'a str> {
    let bare = |i: &'a str| i.strip_prefix(CAPABILITY_PREFIX).unwrap_or(i);
    let (wanted, attribute) = match name.split_once('/') {
        Some((interface, attribute)) => (Some(interface), attribute),
        None => (None, name),
    };
    let mut found =
        interfaces.into_iter().map(bare).filter(|i| wanted.is_none_or(|w| w == *i)).filter(|i| attributes_of(i).any(|a| a == attribute));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_and_has_no_duplicates() {
        assert!(ATTRIBUTES.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn attributes_are_placed_among_the_routes_interfaces() {
        let cast = ["port1/systems/zero/capability-interfaces/media-player", "port1/systems/zero/capability-interfaces/speaker"];
        assert_eq!(interface_of(cast, "volume"), Some("speaker"));
        assert_eq!(interface_of(cast, "playback-state"), Some("media-player"));
        assert_eq!(interface_of(cast, "speaker/muted"), Some("speaker"));
        assert_eq!(interface_of(cast, "media-player/muted"), None, "not that interface's attribute");
        assert_eq!(interface_of(cast, "brightness"), None, "not the route's interface");
        assert_eq!(interface_of(["power"], "power"), Some("power"));
        assert_eq!(interface_of(["color-temperature"], "color-temperature-in-kelvin"), Some("color-temperature"));
        assert_eq!(interface_of(["carbon-dioxide-concentration-sensor", "flow-sensor"], "measured-value"), None, "ambiguous");
        assert_eq!(interface_of(["carbon-dioxide-concentration-sensor", "flow-sensor"], "flow-sensor/measured-value"), Some("flow-sensor"));
        assert_eq!(attributes_of("speaker").collect::<Vec<_>>(), ["muted", "volume"]);
    }
}
