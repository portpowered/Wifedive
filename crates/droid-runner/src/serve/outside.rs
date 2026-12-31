//! The owner's home and address book through Port OS, for the tabs that reach them: each question has a thread of
//! its own, so none holds up the panel. Port OS decides what a droid may do; what is refused here is only what makes no
//! sense to send.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use droid_apps::home::{Device, Film, Home, Media, People, Person, Reading, Reply, Sent, drawable};
use portos_cloud::controller::{BlockingController, ControllerError};
use serde_json::{Value, json};

use super::folder::last_part;
use crate::mp4::Mp4;

/// How long a device has to answer a command.
const COMMAND_WITHIN: Duration = Duration::from_secs(35);
/// How long an address book has. The first look at one takes the longest.
const PEOPLE_WITHIN: Duration = Duration::from_mins(1);
/// How long a message has: Port OS waits two minutes for it and then says what it knows.
const MESSAGE_WITHIN: Duration = Duration::from_secs(140);
/// What a film is coded in, in bits a second.
const FILM_BITRATE: u32 = 1_200_000;
/// The longest reason that is passed on, in letters.
const REASON_MAX: usize = 200;
/// Before the name of a capability in Port OS.
const CAPABILITY: &str = "port1/systems/zero/capability-interfaces/";
const MESSAGING: &str = "messaging";
const CONTACTS: &str = "contacts-provider";
/// The letters of a name with the end of its number: both fit on the message sheet's first line.
const NAME_BY_NUMBER: usize = 26;

/// What is asked of Port OS.
trait Cloud: Send + Sync + 'static {
    fn endpoints(&self, owner: &str) -> Result<Vec<Value>, ControllerError>;
    fn state(&self, endpoint: &str) -> Result<Value, ControllerError>;
    /// Sends `message`, such as `power/turn-on`, and answers with the body of the reply.
    fn send(&self, endpoint: &str, message: &str, body: Value, within: Duration) -> Result<Value, ControllerError>;
}

impl Cloud for BlockingController {
    fn endpoints(&self, owner: &str) -> Result<Vec<Value>, ControllerError> {
        BlockingController::endpoints(self, owner)
    }
    fn state(&self, endpoint: &str) -> Result<Value, ControllerError> {
        self.endpoint_state(endpoint)
    }
    fn send(&self, endpoint: &str, message: &str, body: Value, within: Duration) -> Result<Value, ControllerError> {
        let (interface, name) = message.split_once('/').unwrap_or((message, ""));
        BlockingController::send(self, endpoint, interface, name, body, within).map(|mut reply| reply["body"].take())
    }
}

pub struct PortOsHome {
    cloud: Arc<dyn Cloud>,
    owner: String,
    /// The device that the droid is on.
    own: String,
}

impl PortOsHome {
    /// What the owner of `session` has, but for the device `own`.
    #[must_use]
    pub fn new(controller: BlockingController, session: &str, own: &str) -> PortOsHome {
        PortOsHome::with(Arc::new(controller), session, own)
    }

    fn with(cloud: Arc<dyn Cloud>, session: &str, own: &str) -> PortOsHome {
        let owner = session.split_once("/agent-sessions/").map_or(session, |(owner, _)| owner);
        PortOsHome { cloud, owner: owner.to_owned(), own: own.to_owned() }
    }

    /// Asks on a thread of its own. When that cannot be started, the answer never comes, and the tab says so.
    fn ask<T: Send + 'static>(&self, question: impl FnOnce(&dyn Cloud) -> T + Send + 'static) -> Reply<T> {
        let (tell, reply) = channel();
        let cloud = Arc::clone(&self.cloud);
        let asked = std::thread::Builder::new().name("droid-outside".into()).spawn(move || _ = tell.send(question(&*cloud)));
        if let Err(e) = asked {
            tracing::error!(error = %e, "Port OS could not be asked: a thread could not be started");
        }
        reply
    }
}

impl Home for PortOsHome {
    fn devices(&self) -> Reply<Result<Vec<Device>, String>> {
        let (owner, own) = (self.owner.clone(), self.own.clone());
        self.ask(move |cloud| {
            let all = cloud.endpoints(&owner).map_err(|e| told("the devices", &e))?;
            let device =
                |e: &Value| Device { id: text(&e["id"]), name: text(&e["name"]["value"]), kind: text(&e["type"]), takes: takes(e) };
            Ok(all.iter().filter(|e| last_part(&text(&e["id"])) != last_part(&own) && !writes(e)).map(device).collect())
        })
    }

    fn readings(&self, device: &str) -> Reply<Result<Vec<Reading>, String>> {
        let device = device.to_owned();
        self.ask(move |cloud| {
            let state = cloud.state(&device).map_err(|e| told("the state of a device", &e))?;
            let reading = |a: &Value| {
                Some(Reading {
                    of: format!("{}/{}", a["namespace"].as_str()?.strip_prefix(CAPABILITY)?, a["name"].as_str()?),
                    value: Some(a["value"].clone()).filter(|value| value.is_object() && a["error"].is_null()),
                    fresh: a["freshness"] == "FRESH",
                })
            };
            Ok(state["attributes"].as_array().into_iter().flatten().filter_map(reading).collect())
        })
    }

    fn command(&self, device: &str, message: &str, body: Value) -> Reply<Sent> {
        let (device, message) = (device.to_owned(), message.to_owned());
        self.ask(move |cloud| sent("a command", cloud.send(&device, &message, body, COMMAND_WITHIN)))
    }

    fn people(&self) -> Reply<Result<People, String>> {
        let owner = self.owner.clone();
        self.ask(move |cloud| {
            let all = cloud.endpoints(&owner).map_err(|e| told("the accounts", &e))?;
            let accounts: Vec<&Value> = all.iter().filter(|e| writes(e)).collect();
            let mut people = Vec::new();
            let mut missing = None;
            for (i, account) in accounts.iter().enumerate() {
                let id = text(&account["id"]);
                match cloud.send(&id, "contacts-provider/list-contacts", json!({}), PEOPLE_WITHIN) {
                    Ok(book) => {
                        // A name that the panel cannot draw would hide everybody in the book.
                        let name = || drawable(&text(&account["name"]["value"])).unwrap_or_else(|| format!("account {}", i + 1));
                        let of = if accounts.len() > 1 { format!(" ({})", name()) } else { String::new() };
                        people.extend(persons(&book, &id, &of));
                    }
                    Err(e) => missing = Some(told("an address book", &e)),
                }
            }
            match missing {
                Some(why) if people.is_empty() => Err(why),
                missing => Ok(People { people, missing }),
            }
        })
    }

    fn write(&self, to: &Person, text: &str, media: Option<Media>) -> Reply<Sent> {
        let mut body = json!({ "contactUri": to.address });
        if !text.is_empty() {
            body["text"] = text.into();
        }
        let account = to.account.clone();
        self.ask(move |cloud| {
            if let Some(media) = media {
                let (kind, file) = match media {
                    Media::Picture(png) => ("image/png", png),
                    Media::Film(film) => match file(&film) {
                        Some(mp4) => ("video/mp4", mp4),
                        None => return Sent::Refused("the film could not be made. Nothing was sent".into()),
                    },
                };
                body["media"] = json!({ "mimeType": kind, "data": STANDARD.encode(file) });
            }
            sent("a message", cloud.send(&account, "messaging/send-message", body, MESSAGE_WITHIN))
        })
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The messages that an endpoint takes, such as `power/turn-on`.
fn takes(endpoint: &Value) -> Vec<String> {
    let interfaces = endpoint["interfaces"].as_array().into_iter().flatten();
    let of = |interface: &Value| {
        let name = interface["name"].as_str().and_then(|name| name.strip_prefix(CAPABILITY)).unwrap_or_default().to_owned();
        let messages = interface["messages"].as_array().cloned().unwrap_or_default();
        messages.into_iter().filter(|_| !name.is_empty()).map(|m| format!("{name}/{}", text(&m["name"]))).collect::<Vec<_>>()
    };
    interfaces.flat_map(of).collect()
}

/// Whether an endpoint is an account that messages are sent from.
fn writes(endpoint: &Value) -> bool {
    let has = |capability: &str| {
        let names = endpoint["interfaces"].as_array().into_iter().flatten().filter_map(|i| i["name"].as_str());
        names.filter_map(|name| name.strip_prefix(CAPABILITY)).any(|name| name == capability)
    };
    has(MESSAGING) && has(CONTACTS)
}

/// The people in the address book of `account`, each with the end of the phone number, the company, if there are any, and
/// `of` after the name.
fn persons(book: &Value, account: &str, of: &str) -> Vec<Person> {
    let person = |contact: &Value| {
        let [address, first, last, company, ending] =
            ["uri", "firstName", "lastName", "companyName", "phoneEnding"].map(|field| text(&contact[field]));
        let full = format!("{first} {last}").trim().to_owned();
        // One that the panel cannot draw would hide the person.
        let company = drawable(&company).unwrap_or_default();
        let mut parts = [full, company].into_iter().filter(|part| !part.is_empty());
        let name = numbered(parts.next()?, &ending);
        let name = [name].into_iter().chain(parts).collect::<Vec<_>>().join(", ");
        (!address.is_empty()).then(|| Person { address, account: account.to_owned(), name: format!("{name}{of}") })
    };
    book["contacts"].as_array().into_iter().flatten().filter_map(person).collect()
}

/// `name` with the last four digits of the phone number, which tell an old number from the new one. A long name gives way
/// to them, because the panel cuts a line at its end.
fn numbered(name: String, ending: &str) -> String {
    if ending.len() != 4 || !ending.bytes().all(|b| b.is_ascii_digit()) {
        return name;
    }
    if name.chars().count() <= NAME_BY_NUMBER {
        return format!("{name} ...{ending}");
    }
    let start: String = name.chars().take(NAME_BY_NUMBER - 2).collect();
    format!("{}.. ...{ending}", start.trim_end())
}

/// A film as an MP4 file.
fn file(film: &Film) -> Option<Vec<u8>> {
    #[allow(clippy::cast_precision_loss)] // some hundred milliseconds
    let rate = 1000.0 / film.each_ms.max(1) as f32;
    let coded = skydive_rtc::code_film(&film.pictures, film.size, rate, FILM_BITRATE)
        .inspect_err(|e| tracing::warn!(error = %e, "a film could not be coded"))
        .ok()?;
    let (first, others) = coded.split_first()?;
    let mut mp4 = Mp4::begin(film.size.0.try_into().ok()?, film.size.1.try_into().ok()?, &first.unit)?;
    for picture in others {
        let at = Duration::from_millis(u64::from(film.each_ms)) * u32::try_from(picture.place).ok()?;
        mp4.picture(at, &picture.unit, picture.key);
    }
    Some(mp4.finish())
}

/// Why `what` could not be read, in words for the droid.
fn told(what: &str, e: &ControllerError) -> String {
    tracing::warn!(error = %e, "{what} could not be read");
    reason(e)
}

fn sent(what: &str, reply: Result<Value, ControllerError>) -> Sent {
    match reply {
        Ok(_) => Sent::Taken,
        Err(ControllerError::OutcomeUnknown) => {
            tracing::warn!("nobody knows whether {what} got there");
            Sent::Unknown
        }
        Err(e) => {
            tracing::warn!(error = %e, "{what} was not taken");
            Sent::Refused(reason(&e))
        }
    }
}

fn reason(e: &ControllerError) -> String {
    match e {
        ControllerError::Refused { code, message } => {
            let why = if message.is_empty() { code } else { message };
            why.chars().take(REASON_MAX).collect()
        }
        ControllerError::NotLinked | ControllerError::TokenExpired | ControllerError::Unauthorized => {
            "Port OS does not let this session do that".into()
        }
        _ => "Port OS did not answer".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::RecvTimeoutError;

    use super::*;

    const WAIT: Duration = Duration::from_secs(20);

    /// Port OS with these endpoints, that answers every message with `reply`.
    struct Script {
        endpoints: Vec<Value>,
        reply: Result<Value, ControllerError>,
        sent: Mutex<Vec<(String, String, Value)>>,
    }

    impl Cloud for Script {
        fn endpoints(&self, owner: &str) -> Result<Vec<Value>, ControllerError> {
            assert_eq!(owner, "port1/principals/p");
            Ok(self.endpoints.clone())
        }
        fn state(&self, endpoint: &str) -> Result<Value, ControllerError> {
            Ok(self.endpoints.iter().find(|e| e["id"] == endpoint).cloned().unwrap_or_default())
        }
        fn send(&self, endpoint: &str, message: &str, body: Value, _: Duration) -> Result<Value, ControllerError> {
            self.sent.lock().unwrap().push((endpoint.into(), message.into(), body));
            self.reply.clone()
        }
    }

    fn endpoint(id: &str, takes: &[(&str, &str)]) -> Value {
        let interface =
            |(name, message): &(&str, &str)| json!({ "name": format!("{CAPABILITY}{name}"), "messages": [{ "name": message }] });
        json!({ "id": id, "name": { "type": "PLAIN", "value": format!("My {id}") }, "type": "LIGHT",
                "interfaces": takes.iter().map(interface).collect::<Vec<_>>() })
    }

    fn account(id: &str) -> Value {
        endpoint(id, &[(MESSAGING, "send-message"), (CONTACTS, "list-contacts")])
    }

    fn home(endpoints: Vec<Value>, reply: Result<Value, ControllerError>) -> (PortOsHome, Arc<Script>) {
        let script = Arc::new(Script { endpoints, reply, sent: Mutex::default() });
        (PortOsHome::with(Arc::clone(&script) as _, "port1/principals/p/agent-sessions/s", "port1/endpoints/own"), script)
    }

    fn answer<T>(reply: &Reply<T>) -> Result<T, RecvTimeoutError> {
        reply.recv_timeout(WAIT)
    }

    #[test]
    fn the_devices_are_all_but_the_droids_own_and_the_accounts() {
        let own = endpoint("port1/endpoints/own", &[("power", "turn-on")]);
        let (home, _) =
            home(vec![own, account("whatsapp"), endpoint("lamp", &[("power", "turn-on"), ("lock", "unlock")])], Ok(Value::Null));
        let lamp = Device {
            id: "lamp".into(),
            name: "My lamp".into(),
            kind: "LIGHT".into(),
            takes: vec!["power/turn-on".into(), "lock/unlock".into()],
        };
        assert_eq!(answer(&home.devices()).unwrap(), Ok(vec![lamp]));
    }

    #[test]
    fn a_reading_with_an_error_is_not_known_and_a_stale_one_is_old() {
        let mut lamp = endpoint("lamp", &[]);
        lamp["attributes"] = json!([
            { "namespace": format!("{CAPABILITY}power"), "name": "power", "value": { "value": "ON" }, "freshness": "STALE" },
            { "namespace": format!("{CAPABILITY}speaker"), "name": "volume", "error": { "code": "PROVIDER_NO_STATE" } },
            { "namespace": "somebody/elses", "name": "thing", "value": { "value": 1 } },
        ]);
        let (home, _) = home(vec![lamp], Ok(Value::Null));
        let power = Reading { of: "power/power".into(), value: Some(json!({ "value": "ON" })), fresh: false };
        let volume = Reading { of: "speaker/volume".into(), value: None, fresh: false };
        assert_eq!(answer(&home.readings("lamp")).unwrap(), Ok(vec![power, volume]));
    }

    #[test]
    fn people_have_their_company_number_and_book_after_their_name() {
        let contact = |uri: &str, first: &str, last: &str, company: &str| json!({ "contactId": uri, "uri": uri, "firstName": first, "lastName": last, "companyName": company });
        let mut book = json!({ "contacts": [
            contact("1", "Anna", "Lee", ""), contact("2", "Anna", "Lee", "Acme"), contact("3", "", "", "Pizza"), contact("", "No", "address", ""),
            contact("5", "", "", ""), contact("6", "Li", "", "\u{660e}"),
        ] });
        for (i, ending) in ["0123", "4567", "16045550111", "", "", "\u{663}\u{663}"].into_iter().enumerate() {
            book["contacts"][i]["phoneEnding"] = ending.into();
        }
        let names = |accounts: Vec<Value>| -> Vec<String> {
            let (home, _) = home(accounts, Ok(book.clone()));
            let people = answer(&home.people()).unwrap().unwrap().people;
            people.into_iter().map(|p| format!("{} at {} {}", p.name, p.account, p.address)).collect()
        };
        assert_eq!(
            names(vec![account("a"), endpoint("lamp", &[])]),
            ["Anna Lee ...0123 at a 1", "Anna Lee ...4567, Acme at a 2", "Pizza at a 3", "Li at a 6"]
        );
        let mut other = account("b");
        other["name"]["value"] = "\u{674e}".into();
        let both = names(vec![account("a"), other]);
        assert_eq!(both[4], "Anna Lee ...0123 (account 2) at b 1");
        assert_eq!((both[2].as_str(), both[6].as_str()), ("Pizza (My a) at a 3", "Pizza (account 2) at b 3"));
        assert_eq!(names(vec![]), Vec::<String>::new());
    }

    #[test]
    fn a_long_name_gives_way_to_the_end_of_its_number() {
        let long = "Anna Maria Lee of the Third Floor";
        assert_eq!(numbered(long.into(), "0123"), "Anna Maria Lee of the Th.. ...0123");
        assert_eq!(numbered(long[..26].into(), "0123"), "Anna Maria Lee of the Thir ...0123");
        assert_eq!(numbered(long.into(), ""), long);
    }

    #[test]
    fn what_became_of_a_command_or_a_message_is_told() {
        let refused = |code: &str, message: &str| Err(ControllerError::Refused { code: code.into(), message: message.into() });
        for (reply, told) in [
            (Ok(Value::Null), Sent::Taken),
            (refused("RATE_LIMIT_EXCEEDED", "nothing was sent"), Sent::Refused("nothing was sent".into())),
            (refused("OFFLINE", ""), Sent::Refused("OFFLINE".into())),
            (Err(ControllerError::OutcomeUnknown), Sent::Unknown),
            (Err(ControllerError::Timeout), Sent::Refused("Port OS did not answer".into())),
            (Err(ControllerError::TokenExpired), Sent::Refused("Port OS does not let this session do that".into())),
        ] {
            let (home, script) = home(vec![], reply);
            assert_eq!(answer(&home.command("lamp", "power/turn-on", json!({}))).unwrap(), told);
            assert_eq!(script.sent.lock().unwrap().pop().unwrap(), ("lamp".into(), "power/turn-on".into(), json!({})));
        }
        let (home, _) = home(vec![account("a")], Err(ControllerError::Timeout));
        assert_eq!(answer(&home.people()).unwrap(), Err("Port OS did not answer".into()), "not an empty address book");
    }

    #[test]
    fn a_message_has_its_text_and_its_picture_or_film_as_a_file() {
        let (home, script) = home(vec![], Ok(json!({})));
        let anna = Person { address: "uri".into(), account: "a".into(), name: "Anna".into() };
        let sends = |text: &str, media: Option<Media>| {
            assert_eq!(answer(&home.write(&anna, text, media)).unwrap(), Sent::Taken);
            let (account, message, body) = script.sent.lock().unwrap().pop().unwrap();
            assert_eq!((account.as_str(), message.as_str()), ("a", "messaging/send-message"));
            body
        };
        assert_eq!(sends("Hi", None), json!({ "contactUri": "uri", "text": "Hi" }));
        assert_eq!(
            sends("", Some(Media::Picture(b"png".to_vec()))),
            json!({ "contactUri": "uri", "media": { "mimeType": "image/png", "data": STANDARD.encode("png") } })
        );
        let pictures: Vec<Vec<u8>> = (0..16u8).map(|i| [i * 9, 90, 200, 255].repeat(64 * 32)).collect();
        let body = sends("See", Some(Media::Film(Film { size: (64, 32), pictures, each_ms: 125 })));
        let mp4 = STANDARD.decode(body["media"]["data"].as_str().unwrap()).unwrap();
        assert_eq!((body["media"]["mimeType"].as_str(), &mp4[4..8]), (Some("video/mp4"), b"ftyp".as_slice()));
        let mvhd = mp4.windows(4).position(|w| w == b"mvhd").unwrap() + 20;
        let ms = u32::from_be_bytes(mp4[mvhd..mvhd + 4].try_into().unwrap());
        assert!((1500..=2000).contains(&ms), "{ms}");

        script.sent.lock().unwrap().clear();
        assert!(matches!(answer(&home.write(&anna, "", Some(Media::Film(Film::default())))).unwrap(), Sent::Refused(_)));
        assert!(script.sent.lock().unwrap().is_empty(), "nothing is sent without its film");
    }
}
