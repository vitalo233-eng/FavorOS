//! Printers through CUPS command-line tools: `lpstat` / `lpoptions` (queues and state),
//! `lpinfo` (USB and network devices, drivers), `lpadmin` (add / remove / default) and `lp`
//! (test page). IPP Everywhere / AirPrint printers are added driverless (`-m everywhere`).
//! Calls block for up to a few seconds: run them off the UI thread.

use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Printer {
    pub name: String,
    pub info: String,
    pub model: String,
    pub uri: String,
    /// 3 idle, 4 printing, 5 stopped (IPP printer-state).
    pub state: i32,
    pub reasons: String,
    pub is_default: bool,
    pub jobs: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Device {
    pub uri: String,
    pub class: String,
    pub info: String,
    pub make_model: String,
}

fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    let sbin = format!("/usr/sbin/{cmd}");
    let bin = if !cmd.contains('/') && std::path::Path::new(&sbin).exists() {
        sbin.as_str()
    } else {
        cmd
    };
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().last().unwrap_or("failed").trim().trim_start_matches(&format!("{cmd}: ")).to_string())
    }
}

/// CUPS is installed and its scheduler answers.
pub fn available() -> bool {
    std::path::Path::new("/usr/sbin/cupsd").exists() && run("lpstat", &["-r"]).is_ok_and(|s| s.contains("is running"))
}

/// `lpoptions -p NAME` → `key=value` pairs (values may be quoted with ').
pub fn parse_options(line: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = line.trim().chars().peekable();
    while chars.peek().is_some() {
        let key: String = chars.by_ref().take_while(|c| *c != '=').collect();
        let mut val = String::new();
        if chars.peek() == Some(&'\'') {
            chars.next();
            for c in chars.by_ref() {
                if c == '\'' {
                    break;
                }
                val.push(c);
            }
            while chars.peek() == Some(&' ') {
                chars.next();
            }
        } else {
            val = chars.by_ref().take_while(|c| *c != ' ').collect();
        }
        let key = key.trim().to_string();
        if !key.is_empty() {
            out.push((key, val));
        }
    }
    out
}

/// `lpstat -v` → (name, uri).
pub fn parse_devices_for(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("device for ")?;
            let (name, uri) = rest.split_once(": ")?;
            Some((name.trim().to_string(), uri.trim().to_string()))
        })
        .collect()
}

pub fn list() -> Vec<Printer> {
    let default = run("lpstat", &["-d"]).ok().and_then(|t| t.split(": ").nth(1).map(|s| s.trim().to_string())).unwrap_or_default();
    let uris = parse_devices_for(&run("lpstat", &["-v"]).unwrap_or_default());
    let jobs = run("lpstat", &["-o"]).unwrap_or_default();
    uris.into_iter()
        .map(|(name, uri)| {
            let opts = parse_options(&run("lpoptions", &["-p", &name]).unwrap_or_default());
            let get = |k: &str| opts.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()).unwrap_or_default();
            let prefix = format!("{name}-");
            Printer {
                info: get("printer-info"),
                model: get("printer-make-and-model"),
                state: get("printer-state").parse().unwrap_or(3),
                reasons: get("printer-state-reasons").replace("none", ""),
                is_default: name == default,
                jobs: jobs.lines().filter(|l| l.starts_with(&prefix)).count(),
                uri,
                name,
            }
        })
        .collect()
}

/// `lpinfo -l -v` blocks.
pub fn parse_lpinfo(text: &str) -> Vec<Device> {
    let mut out: Vec<Device> = Vec::new();
    for l in text.lines() {
        let t = l.trim();
        if let Some(uri) = t.strip_prefix("Device: uri = ") {
            out.push(Device { uri: uri.trim().to_string(), ..Default::default() });
        } else if let Some(d) = out.last_mut() {
            if let Some((k, v)) = t.split_once(" = ") {
                match k.trim() {
                    "class" => d.class = v.trim().to_string(),
                    "info" => d.info = v.trim().to_string(),
                    "make-and-model" => d.make_model = v.trim().to_string(),
                    _ => {}
                }
            }
        }
    }
    // Only real devices: skip bare backend schemes ("socket", "ipp", …) and unknown models.
    out.retain(|d| d.uri.contains("://") && d.uri.len() > 10);
    out
}

/// Connected and network printers not added yet.
pub fn discover() -> Vec<Device> {
    let known: Vec<String> = parse_devices_for(&run("lpstat", &["-v"]).unwrap_or_default()).into_iter().map(|(_, u)| u).collect();
    let mut devs = parse_lpinfo(&run("lpinfo", &["-l", "-v", "--timeout", "6"]).unwrap_or_default());
    devs.retain(|d| !known.contains(&d.uri));
    // Prefer driverless IPP entries when the same printer shows up several times.
    devs.sort_by_key(|d| (!d.uri.starts_with("ipp"), d.info.clone()));
    devs
}

/// Queue name from a model: letters, digits, '-' and '_' only.
pub fn queue_name(model: &str, existing: &[String]) -> String {
    let mut base: String = model
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect::<String>()
        .split('_')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if base.is_empty() {
        base = "Printer".into();
    }
    base.truncate(40);
    let mut name = base.clone();
    let mut n = 2;
    while existing.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

fn is_driverless(uri: &str) -> bool {
    uri.starts_with("ipp://") || uri.starts_with("ipps://") || (uri.starts_with("dnssd://") && uri.contains("_ipp"))
}

/// Adds `dev` as a queue: driverless for IPP printers, otherwise the best matching driver.
pub fn add(dev: &Device) -> Result<String, String> {
    let existing: Vec<String> = parse_devices_for(&run("lpstat", &["-v"]).unwrap_or_default()).into_iter().map(|(n, _)| n).collect();
    let label = if dev.make_model.is_empty() || dev.make_model == "Unknown" { &dev.info } else { &dev.make_model };
    let name = queue_name(label, &existing);
    let model = if is_driverless(&dev.uri) {
        "everywhere".to_string()
    } else {
        let drivers = run("lpinfo", &["-m", "--make-and-model", &dev.make_model]).unwrap_or_default();
        drivers.lines().next().and_then(|l| l.split_whitespace().next()).map(String::from).ok_or("no driver found for this printer")?
    };
    run("lpadmin", &["-p", &name, "-E", "-v", &dev.uri, "-m", &model, "-D", label])?;
    // The first real printer becomes the default (instead of «Print to PDF»).
    let default = run("lpstat", &["-d"]).ok().and_then(|t| t.split(": ").nth(1).map(|s| s.trim().to_string())).unwrap_or_default();
    if default.is_empty() || default == "PDF" {
        let _ = run("lpadmin", &["-d", &name]);
    }
    Ok(name)
}

/// Adds a network printer by host name or IP (IPP Everywhere, then IPPS).
pub fn add_by_address(host: &str) -> Result<String, String> {
    let host = host.trim().trim_start_matches("ipp://").trim_start_matches("ipps://").trim_end_matches('/');
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("invalid address".into());
    }
    let mut last = String::new();
    for uri in [format!("ipp://{host}/ipp/print"), format!("ipps://{host}/ipp/print")] {
        let dev = Device { uri, class: "network".into(), info: host.to_string(), make_model: host.to_string() };
        match add(&dev) {
            Ok(n) => return Ok(n),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub fn remove(name: &str) -> Result<(), String> {
    run("lpadmin", &["-x", name]).map(|_| ())
}

pub fn set_default(name: &str) -> Result<(), String> {
    run("lpadmin", &["-d", name]).map(|_| ())
}

pub fn test_page(name: &str) -> Result<(), String> {
    let page = ["/usr/share/favor/testpage.pdf", "/usr/share/cups/data/testprint", "/usr/share/cups/data/default-testpage.pdf"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .ok_or("no test page in this system")?;
    run("lp", &["-d", name, "-t", "FavorOS", page]).map(|_| ())
}

pub fn cancel_all(name: &str) -> Result<(), String> {
    run("cancel", &["-a", name]).map(|_| ())
}

/// Options for `lp` from a print dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJob {
    pub printer: String,
    pub copies: u32,
    /// "" = all, otherwise "1-3,5".
    pub pages: String,
    pub duplex: bool,
    pub landscape: bool,
    pub grayscale: bool,
}

pub fn lp_args(job: &PrintJob, file: &str) -> Vec<String> {
    let mut a = vec!["-d".to_string(), job.printer.clone(), "-n".into(), job.copies.max(1).to_string()];
    if !job.pages.trim().is_empty() {
        a.push("-P".into());
        a.push(job.pages.trim().replace(' ', ""));
    }
    a.push("-o".into());
    a.push(if job.duplex { "sides=two-sided-long-edge".into() } else { "sides=one-sided".into() });
    if job.landscape {
        a.push("-o".into());
        a.push("landscape".into());
    }
    if job.grayscale {
        a.push("-o".into());
        a.push("print-color-mode=monochrome".into());
    }
    a.push("--".into());
    a.push(file.to_string());
    a
}

pub fn print(job: &PrintJob, file: &str) -> Result<String, String> {
    let args = lp_args(job, file);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run("lp", &refs).map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let o = parse_options("copies=1 device-uri=ipp://10.0.0.5/ipp/print printer-info='Office HP' printer-make-and-model='HP LaserJet Pro M404' printer-state=3 printer-state-reasons=none");
        assert!(o.contains(&("printer-info".into(), "Office HP".into())));
        assert!(o.contains(&("printer-make-and-model".into(), "HP LaserJet Pro M404".into())));
        assert!(o.contains(&("printer-state".into(), "3".into())));
        assert_eq!(parse_devices_for("device for HP_M404: ipp://10.0.0.5/ipp/print\ndevice for PDF: cups-pdf:/\n"), vec![
            ("HP_M404".to_string(), "ipp://10.0.0.5/ipp/print".to_string()),
            ("PDF".to_string(), "cups-pdf:/".to_string()),
        ]);
        let li = "Device: uri = socket\n        class = network\n        info = AppSocket/HP JetDirect\nDevice: uri = usb://Brother/HL-L2350DW?serial=E78\n        class = direct\n        info = Brother HL-L2350DW series\n        make-and-model = Brother HL-L2350DW series\n        device-id = MFG:Brother;\n";
        let d = parse_lpinfo(li);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].make_model, "Brother HL-L2350DW series");
        assert_eq!(queue_name("Brother HL-L2350DW series", &["Brother_HL-L2350DW_series".into()]), "Brother_HL-L2350DW_series_2");
        assert_eq!(queue_name("Офис", &[]), "Printer");
        let job = PrintJob { printer: "P".into(), copies: 2, pages: "1-3, 5".into(), duplex: true, landscape: false, grayscale: true };
        assert_eq!(lp_args(&job, "/tmp/a.pdf").join(" "), "-d P -n 2 -P 1-3,5 -o sides=two-sided-long-edge -o print-color-mode=monochrome -- /tmp/a.pdf");
        assert!(is_driverless("ipps://x/ipp/print") && !is_driverless("usb://HP/x"));
    }
}
