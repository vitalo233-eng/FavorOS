//! The device a program is shown (`favor_config::devices`), told to Android as properties that count
//! for the uid of that program alone: `favor.dev.u<uid>.<property>` for its C library and
//! `favor.gl.u<uid>` for ANGLE. `favor.cpu.u<uid>` is the number of processor cores it sees: only a
//! number, its threads still run on all of them.

use crate::config::{UserAndroidConfig, UserPaths};
use favor_config::devices::{self, Choices, Device};

fn properties(uid: u32, device: Option<&Device>, cores: u32) -> Vec<(String, String)> {
    let real = Device::default();
    let device = device.unwrap_or(&real);
    let mut out: Vec<(String, String)> =
        device.properties().into_iter().map(|(name, value)| (format!("favor.dev.u{uid}.{name}"), value.to_string())).collect();
    let card = if device.gpu.is_empty() { String::new() } else { format!("{},{}", device.gpu_maker, device.gpu) };
    out.push((format!("favor.gl.u{uid}"), card));
    out.push((format!("favor.cpu.u{uid}"), if cores == 0 { String::new() } else { cores.to_string() }));
    out
}

/// The properties for the start of Android.
pub fn props(cfg: &UserAndroidConfig, packages: &str) -> Vec<String> {
    let choices = cfg.device_choices();
    let total = devices::computer_cores();
    let of = |package: &String| {
        let (device, cores) = (choices.device_of(package), choices.cores_of(package, total));
        if device.is_none() && cores == 0 {
            return None;
        }
        Some(properties(crate::gpu::uid_in(packages, package)?, device.as_ref(), cores))
    };
    let all = choices.apps.keys().filter_map(of).flatten();
    all.filter(|(_, value)| !value.is_empty()).map(|(name, value)| format!("{name}={value}")).collect()
}

/// Sets the properties given as pairs; a program that runs under other names starts anew.
const APPLY: &str = r#"
package=$1; shift; changed=
while [ $# -gt 1 ]; do
    [ "$(getprop "$1")" = "$2" ] || { setprop "$1" "$2"; changed=1; }
    shift 2
done
[ -z "$changed" ] || am force-stop "$package"
"#;

/// Shows a program its device before it starts.
pub fn before_start(paths: &UserPaths, package: &str) {
    let Some(pid) = crate::state::RuntimeState::load(paths).init_pid else { return };
    let Some(uid) = crate::gpu::uid_in(&crate::gpu::packages(paths), package).filter(|u| *u >= 10_000) else { return };
    let choices = UserAndroidConfig::load(&paths.user_config).device_choices();
    let cores = choices.cores_of(package, devices::computer_cores());
    let pairs = properties(uid, choices.device_of(package).as_ref(), cores);
    let mut args = vec!["/system/bin/sh", "-c", APPLY, "sh", package];
    args.extend(pairs.iter().flat_map(|(name, value)| [name.as_str(), value.as_str()]));
    if let Err(e) = crate::container::exec_in_container_pid(pid, &args) {
        eprintln!("[favor-droid] {package}: the device was not set: {e}");
    }
}

fn known(choices: &Choices, id: &str) -> Result<String, String> {
    match id {
        "" | devices::AUTO => Ok(String::new()),
        id if choices.exists(id) => Ok(id.to_string()),
        id => Err(format!("no such device: {id}")),
    }
}

/// Remembers the device of one program (`Some`) or of games.
pub fn choose(paths: &UserPaths, package: Option<&str>, id: &str) -> Result<(), String> {
    let _lock = UserAndroidConfig::lock(&paths.user_config);
    let mut cfg = UserAndroidConfig::load(&paths.user_config);
    let id = known(&cfg.device_choices(), id)?;
    match package {
        Some(package) if !devices::offered_for(package) => return Err(format!("{package} is always shown this computer")),
        Some(package) => {
            let Some(app) = cfg.apps.get_mut(package) else { return Err(format!("{package} is not installed")) };
            app.device = id;
        }
        None => cfg.game_device = id,
    }
    cfg.save(&paths.user_config)
}

/// Remembers how many processor cores a program sees; 0: all.
pub fn choose_cores(paths: &UserPaths, package: &str, cores: &str) -> Result<(), String> {
    let cores = cores.parse::<u32>().map_err(|_| format!("not a number of cores: {cores}"))?;
    if !devices::offered_for(package) {
        return Err(format!("{package} always sees all cores"));
    }
    let _lock = UserAndroidConfig::lock(&paths.user_config);
    let mut cfg = UserAndroidConfig::load(&paths.user_config);
    let Some(app) = cfg.apps.get_mut(package) else { return Err(format!("{package} is not installed")) };
    app.cores = if cores < devices::computer_cores() { cores } else { 0 };
    cfg.save(&paths.user_config)
}

/// More would not fit on a page.
const MOST: usize = 64;

/// `device list`, `device set new|<id> <JSON>`, `device remove <id>`.
pub fn command(paths: &UserPaths, args: &[String]) -> Result<(), String> {
    let _lock = UserAndroidConfig::lock(&paths.user_config);
    let mut cfg = UserAndroidConfig::load(&paths.user_config);
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["list"] => {
            for e in cfg.device_choices().all() {
                println!("{:<34} {}: {}", e.id, e.device.name, e.device.details());
            }
            Ok(())
        }
        ["set", id, json] => {
            let device = serde_json::from_str::<Device>(json).map_err(|e| format!("device: {e}"))?.tidy();
            if device.name.is_empty() {
                return Err("a device needs a name, a model, a processor or a card".into());
            }
            let id = match *id {
                "new" if cfg.devices.len() >= MOST => return Err(format!("no more than {MOST} devices")),
                "new" => (1..).map(|n| format!("own-{n}")).find(|id| !cfg.devices.contains_key(id)).unwrap_or_default(),
                id if cfg.devices.contains_key(id) => id.to_string(),
                id => return Err(format!("no such device: {id}")),
            };
            println!("{id}");
            cfg.devices.insert(id, device);
            cfg.save(&paths.user_config)
        }
        ["remove", id] => {
            cfg.devices.remove(*id).ok_or_else(|| format!("no such device: {id}"))?;
            // Its number may be given to another one.
            cfg.apps.values_mut().filter(|a| a.device == *id).for_each(|a| a.device.clear());
            if cfg.game_device == *id {
                cfg.game_device.clear();
            }
            cfg.save(&paths.user_config)
        }
        _ => Err("usage: favor-droid device list | set new|<id> <json> | remove <id>".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "org.game 10121 0 /data x\norg.notes 10122 0 /data x\n";

    #[test]
    fn only_programs_with_a_device_get_names() {
        let mut cfg = UserAndroidConfig::default();
        cfg.apps.entry("org.game".into()).or_default().device = "galaxy-s24-ultra".into();
        cfg.apps.entry("org.notes".into()).or_default();
        cfg.apps.entry("org.gone".into()).or_default().device = "galaxy-s24-ultra".into();
        let props = props(&cfg, LIST);
        assert!(props.iter().all(|p| p.contains(".u10121")));
        assert!(props.contains(&"favor.dev.u10121.ro.product.model=SM-S928B".to_string()));
        assert!(props.contains(&"favor.gl.u10121=Qualcomm,Adreno (TM) 750".to_string()));
    }

    #[test]
    fn this_computer_takes_the_names_back() {
        assert!(properties(10121, None, 0).iter().all(|(_, value)| value.is_empty()));
        assert_eq!(properties(10121, None, 0).len(), properties(10121, Some(&Device { gpu: "x".into(), ..Default::default() }), 8).len());
        assert!(properties(10121, None, 8).contains(&("favor.cpu.u10121".to_string(), "8".to_string())));
    }
}
