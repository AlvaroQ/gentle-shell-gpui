//! `gentle-device`: how agents (and the user's terminal) use simulators and
//! emulators inside the app. The shim runs `gentle-shell-gpui --device …`;
//! this process hands the request to the running app (which starts the hub,
//! boots the device and shows its tab), then reads the hub directly to wait
//! for the device and print how to drive it with `agent-device`.

use std::time::{Duration, Instant};

use gentle_core::devices::{Device, Platform, State, agent_devices};

use super::{find_device, hub};
use crate::features::setup::devices as setup;
use crate::platform::instance;

const USAGE: &str = "\
gentle-device: the devices in Gentle Shell's device panel

  gentle-device list               every iOS simulator and Android emulator,
                                   plus Android phones on a cable when
                                   Configuration → Devices allows agents to
                                   use them (an iPhone is never listed)
  gentle-device open <name|id>     boot it (if needed) and show it in the app
  gentle-device close <name|id> [--shutdown]
                                   close its tab; --shutdown also turns it off

Drive an open device with the agent-device command `open` prints.";

/// What a request asks the app's device panel to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Start the hub (for `list`), without showing anything.
    Ensure,
    Open(String),
    Close {
        query: String,
        shutdown: bool,
    },
}

/// The request in `gentle-device`'s arguments.
pub fn parse(args: &[String]) -> Result<Request, String> {
    let rest = |from: usize| {
        args[from..]
            .iter()
            .filter(|a| !a.starts_with("--"))
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    };
    match args.first().map(String::as_str) {
        Some("list") => Ok(Request::Ensure),
        Some("open") if !rest(1).is_empty() => Ok(Request::Open(rest(1))),
        Some("close") if !rest(1).is_empty() => Ok(Request::Close {
            query: rest(1),
            shutdown: args.iter().any(|a| a == "--shutdown"),
        }),
        _ => Err(USAGE.to_string()),
    }
}

/// `gentle-shell-gpui --device <args>`: the exit code.
pub fn run(args: Vec<String>) -> i32 {
    let request = match parse(&args) {
        Ok(request) => request,
        Err(usage) => {
            eprintln!("{usage}");
            return 2;
        }
    };
    let sent = instance::send(&instance::OpenRequest {
        device: Some(args.clone()),
        ..Default::default()
    });
    if !sent {
        eprintln!("gentle-device: the Gentle Shell app isn't running. Open it, then try again.");
        return 1;
    }
    match request {
        Request::Ensure => list(args.iter().any(|a| a == "--json")),
        Request::Open(query) => open(&query),
        Request::Close { .. } => 0,
    }
}

/// The hub's port, once the app started it.
fn wait_for_hub() -> Result<u16, String> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(port) = hub::running_port() {
            return Ok(port);
        }
        if Instant::now() > deadline {
            return Err(
                "The device hub didn't start. In the app: Configuration → Devices → Use devices."
                    .into(),
            );
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn list(json: bool) -> i32 {
    let prefs = setup::prefs();
    let physical = prefs.physical_agents;
    let listed = wait_for_hub()
        .and_then(hub::list)
        .map(|listed| agents_view(listed, prefs));
    let (devices, errors) = match listed {
        Ok(listed) => listed,
        Err(error) => {
            eprintln!("gentle-device: {error}");
            return 1;
        }
    };
    if json {
        let rows: Vec<serde_json::Value> = devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "name": d.name,
                    "id": d.id,
                    "platform": platform_name(d.platform),
                    "os": d.os,
                    "running": d.state.is_running(),
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(rows));
    } else {
        for d in &devices {
            println!(
                "{:<28} {:<8} {:<14} {:<8} {}",
                d.name,
                platform_name(d.platform),
                d.os.as_deref().unwrap_or("-"),
                if d.state.is_running() {
                    "running"
                } else {
                    "off"
                },
                d.id
            );
        }
        if devices.is_empty() {
            println!("{}", empty_message(physical));
        }
    }
    for error in errors {
        eprintln!("gentle-device: {error}");
    }
    0
}

fn open(query: &str) -> i32 {
    let port = match wait_for_hub() {
        Ok(port) => port,
        Err(error) => {
            eprintln!("gentle-device: {error}");
            return 1;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut said_booting = false;
    let prefs = setup::prefs();
    let device = loop {
        let listed = hub::list(port).map(|(d, _)| d).unwrap_or_default();
        let devices = agent_devices(listed.clone(), prefs.physical_agents);
        match lookup(&listed, &devices, query) {
            Lookup::Found(device) if device.state == State::Ready => break device.clone(),
            Lookup::Found(device) if !said_booting => {
                eprintln!("Starting {} in the app's device panel…", device.name);
                said_booting = true;
            }
            Lookup::Found(_) | Lookup::Wait => {}
            Lookup::Missing => {
                eprintln!("{}", not_found(query));
                return 1;
            }
        }
        if Instant::now() > deadline {
            eprintln!("gentle-device: \"{query}\" didn't finish starting in time.");
            return 1;
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    print!("{}", quick_start(&device, setup::AGENT.entry().is_some()));
    0
}

/// One look at the hub's list for `open`.
enum Lookup<'a> {
    Found(&'a Device),
    /// The hub lists devices, but none agents may use goes by that name.
    Missing,
    /// The hub lists nothing yet (it may still be starting).
    Wait,
}

/// Find `query` among `devices` (what agents may use) given `listed`, all the
/// hub sees: a name missing from a list that isn't empty is an error at once,
/// even when every listed device is hidden from agents.
fn lookup<'a>(listed: &[Device], devices: &'a [Device], query: &str) -> Lookup<'a> {
    match find_device(devices, query) {
        Some(device) => Lookup::Found(device),
        None if !listed.is_empty() => Lookup::Missing,
        None => Lookup::Wait,
    }
}

/// The hub's list as agents see it: physical devices stay out of the agent
/// path unless Configuration → Devices allows them (`physical`, read from the
/// settings file because this runs as its own process).
fn for_agents(
    (devices, errors): (Vec<Device>, Vec<String>),
    physical: bool,
) -> (Vec<Device>, Vec<String>) {
    (agent_devices(devices, physical), errors)
}

/// The hub's list as agents see it with Configuration → Devices' switches
/// (`list` and `open` read them from the settings file).
fn agents_view(
    listed: (Vec<Device>, Vec<String>),
    prefs: setup::Prefs,
) -> (Vec<Device>, Vec<String>) {
    for_agents(listed, prefs.physical_agents)
}

/// What `open` prints when no device agents may use has that name or id.
fn not_found(query: &str) -> String {
    format!("gentle-device: no device named \"{query}\". Run `gentle-device list`.")
}

/// What `list` prints when there is nothing to list: phones on a cable are
/// mentioned only when they would be listed.
fn empty_message(physical: bool) -> &'static str {
    if physical {
        "No simulators, emulators or phones on a cable. Install Xcode (iOS) or Android Studio and create one, or connect a phone with USB debugging on."
    } else {
        "No simulators or emulators. Install Xcode (iOS) or Android Studio and create one."
    }
}

fn platform_name(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "ios",
        Platform::Android => "android",
    }
}

/// What `open` prints: the device, and the agent-device calls pinned to it.
fn quick_start(device: &Device, agent_device: bool) -> String {
    let os = device.os.as_deref().unwrap_or(device.platform.label());
    let mut out = format!(
        "{} ({os}) is running in the app's device panel, where the user watches it.\n",
        device.name
    );
    if !agent_device {
        out.push_str(
            "agent-device isn't installed: in the app, Configuration → Devices → Agents can use devices.\n",
        );
        return out;
    }
    let ios = device.platform == Platform::Ios;
    let run = setup::agent_device_prefix(ios, &device.id);
    let app = if ios {
        "com.apple.mobilesafari"
    } else {
        "com.android.chrome"
    };
    out.push_str(&format!(
        "Drive it only with agent-device, pinned to it:\n\
         \x20 {run} open {app}            # launch an app (bundle or package id)\n\
         \x20 {run} snapshot -i           # what's on screen, with @refs\n\
         \x20 {run} press @e3 --settle    # tap an element\n\
         \x20 {run} fill @e5 \"text\" --settle\n\
         \x20 {run} screenshot /tmp/shot.png\n"
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::{
        Lookup, Request, USAGE, agents_view, empty_message, find_device, for_agents, lookup,
        not_found, parse,
    };
    use crate::features::setup::devices::Prefs;
    use gentle_core::devices::{Device, Platform, State};

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn requests_from_arguments() {
        assert_eq!(parse(&args("list --json")), Ok(Request::Ensure));
        assert_eq!(
            parse(&args("open iPhone 17")),
            Ok(Request::Open("iPhone 17".into()))
        );
        assert_eq!(
            parse(&args("close Pixel_7 --shutdown")),
            Ok(Request::Close {
                query: "Pixel_7".into(),
                shutdown: true
            })
        );
        assert!(parse(&args("open")).is_err());
        assert!(parse(&args("boot x")).is_err());
        assert!(parse(&[]).is_err());
    }

    /// `list`'s help says phones can be listed, and that only Android ones
    /// can: an iPhone never reaches agents.
    #[test]
    fn usage_says_only_android_phones_on_a_cable_can_be_listed() {
        let usage = parse(&[]).unwrap_err();
        assert_eq!(usage, USAGE);
        let list = usage
            .lines()
            .skip_while(|l| !l.contains("gentle-device list"))
            .take_while(|l| !l.contains("gentle-device open"))
            .collect::<Vec<_>>()
            .join(" ");
        let list = list.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(list.contains("Android phones on a cable"), "{list}");
        assert!(list.contains("an iPhone is never listed"), "{list}");
        assert!(!list.contains(" phones on a cable only"), "{list}");
    }

    /// The empty `list` mentions phones only when they would be listed.
    #[test]
    fn the_empty_list_mentions_phones_only_when_they_are_allowed() {
        assert!(!empty_message(false).contains("phone"));
        assert!(empty_message(true).contains("phones on a cable"));
        assert!(empty_message(true).contains("USB debugging"));
    }

    /// `open`'s not-found text names the query and no device kind, since a
    /// phone can be asked for too.
    #[test]
    fn open_not_found_names_the_query_and_no_device_kind() {
        let text = not_found("OnePlus BE2029");
        assert!(text.contains("\"OnePlus BE2029\""), "{text}");
        assert!(text.contains("gentle-device list"), "{text}");
        assert!(!text.contains("simulator"), "{text}");
        assert!(!text.contains("emulator"), "{text}");
    }

    /// `list` and `open` filter with the preference that allows physical
    /// devices for agents, not any other switch.
    #[test]
    fn agents_see_phones_only_with_the_physical_agents_preference() {
        let phone = Device {
            platform: Platform::Android,
            id: "31855882".into(),
            name: "OnePlus BE2029".into(),
            state: State::Ready,
            os: None,
            physical: true,
        };
        let ids = |prefs: Prefs| -> Vec<String> {
            agents_view((vec![phone.clone()], Vec::new()), prefs)
                .0
                .into_iter()
                .map(|d| d.id)
                .collect()
        };
        let on = Prefs {
            enabled: true,
            agents: true,
            physical_agents: true,
        };
        assert_eq!(ids(on), vec!["31855882".to_string()]);
        assert!(
            ids(Prefs {
                physical_agents: false,
                ..on
            })
            .is_empty()
        );
    }

    /// `gentle-device list` and `open` never see a phone on a cable, even
    /// asked for by its serial or model; emulators and errors pass through.
    #[test]
    fn agents_get_no_physical_devices() {
        let device = |id: &str, name: &str, physical: bool| Device {
            platform: Platform::Android,
            id: id.into(),
            name: name.into(),
            state: State::Ready,
            os: None,
            physical,
        };
        let (devices, errors) = for_agents(
            (
                vec![
                    device("31855882", "OnePlus BE2029", true),
                    device("emulator-5554", "Pixel_7", false),
                ],
                vec!["adb: offline".into()],
            ),
            false,
        );
        let ids: Vec<&str> = devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["emulator-5554"]);
        assert_eq!(errors, vec!["adb: offline".to_string()]);
        assert!(find_device(&devices, "31855882").is_none());
        assert!(find_device(&devices, "OnePlus BE2029").is_none());
        assert!(find_device(&devices, "Pixel 7").is_some());

        // Allowed in Configuration → Devices, the phone can be listed and found.
        let (devices, _) = for_agents(
            (
                vec![
                    device("31855882", "OnePlus BE2029", true),
                    device("emulator-5554", "Pixel_7", false),
                ],
                Vec::new(),
            ),
            true,
        );
        assert!(find_device(&devices, "31855882").is_some());
        assert!(find_device(&devices, "OnePlus BE2029").is_some());
    }

    /// `open` of a hidden phone fails at once, even with no emulator listed;
    /// it only waits while the hub lists nothing at all.
    #[test]
    fn open_rejects_a_hidden_phone_at_once_and_waits_only_for_an_empty_hub() {
        let device = |id: &str, physical: bool| Device {
            platform: Platform::Android,
            id: id.into(),
            name: id.into(),
            state: State::Ready,
            os: None,
            physical,
        };
        let phone = device("31855882", true);
        let emulator = device("emulator-5554", false);
        let only_phone = vec![phone.clone()];
        let agents_none: Vec<Device> = Vec::new();
        assert!(matches!(
            lookup(&only_phone, &agents_none, "31855882"),
            Lookup::Missing
        ));
        assert!(matches!(lookup(&[], &[], "31855882"), Lookup::Wait));
        let both = vec![phone, emulator.clone()];
        let agents = vec![emulator];
        assert!(matches!(
            lookup(&both, &agents, "emulator-5554"),
            Lookup::Found(d) if d.id == "emulator-5554"
        ));
        assert!(matches!(
            lookup(&both, &agents, "31855882"),
            Lookup::Missing
        ));
    }
}
