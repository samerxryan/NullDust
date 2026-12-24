//! Antivirus / firewall / OS protection summary. Mirrors `electron/services/protection.ts`.

use regex::Regex;

use crate::models::ProtectionStatus;
use crate::util::{js_round, now_ms, DAY_MS};

/// Cheap helper for one-off patterns (the original creates a RegExp per call as well).
fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).map(|r| r.is_match(text)).unwrap_or(false)
}

fn age(ms: i64) -> String {
    let days = (now_ms() - ms).div_euclid(DAY_MS);
    if days <= 0 {
        "today".to_string()
    } else if days == 1 {
        "yesterday".to_string()
    } else {
        format!("{days} days ago")
    }
}

fn freshness(ms: Option<i64>, fresh: i64, stale: i64, points: i64) -> i64 {
    let Some(ms) = ms else { return 0 };
    let days = (now_ms() - ms) as f64 / DAY_MS as f64;
    if days <= fresh as f64 {
        points
    } else if days <= stale as f64 {
        js_round(points as f64 / 2.0) as i64
    } else {
        0
    }
}

fn clamp(n: f64) -> i64 {
    let r = js_round(n) as i64;
    r.clamp(0, 100)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn unknown() -> ProtectionStatus {
    ProtectionStatus {
        provider: "Unknown".to_string(),
        enabled: false,
        realtime: None,
        firewall: None,
        definitions_updated: None,
        last_scan: None,
        score: 0,
        notes: vec!["Protection status is not available on this system".to_string()],
    }
}

/* ---------- Windows ---------- */

#[cfg(windows)]
mod win {
    use serde_json::Value;

    use super::{age, clamp, freshness, matches};
    use crate::models::ProtectionStatus;
    use crate::util::powershell;

    // Dates are converted to epoch ms inside PowerShell; Windows PowerShell 5.1 serializes DateTime as "\/Date(...)\/".
    const WIN_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function ms($d) { if ($d -and $d.Year -gt 1601) { ([DateTimeOffset]$d).ToUnixTimeMilliseconds() } else { $null } }
$s = Get-MpComputerStatus
$mp = $null
if ($s) {
  $mp = [pscustomobject]@{
    AntivirusEnabled = [bool]$s.AntivirusEnabled
    RealTimeProtectionEnabled = [bool]$s.RealTimeProtectionEnabled
    AMRunningMode = [string]$s.AMRunningMode
    SigUpdated = ms $s.AntivirusSignatureLastUpdated
    QuickScan = ms $s.QuickScanEndTime
    FullScan = ms $s.FullScanEndTime
  }
}
$av = @(Get-CimInstance -Namespace root/SecurityCenter2 -ClassName AntiVirusProduct | ForEach-Object {
  [pscustomobject]@{ name = [string]$_.displayName; state = [int]$_.productState }
})
$fw = @(Get-NetFirewallProfile | ForEach-Object {
  [pscustomobject]@{ Name = [string]$_.Name; Enabled = ([string]$_.Enabled -eq 'True') }
})
[pscustomobject]@{ mp = $mp; av = $av; fw = $fw } | ConvertTo-Json -Depth 4 -Compress
"#;

    fn as_array(v: Option<&Value>) -> Vec<&Value> {
        match v {
            Some(Value::Array(items)) => items.iter().collect(),
            Some(Value::Object(_)) => vec![v.unwrap()],
            _ => Vec::new(),
        }
    }

    fn int_of(v: Option<&Value>) -> Option<i64> {
        let v = v?;
        v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64))
    }

    /// Security Center productState: bits 12-15 of the value are 1 when the product is on.
    fn av_is_on(state: Option<i64>) -> bool {
        state.map(|s| ((s >> 12) & 0xf) == 1).unwrap_or(false)
    }

    /// Bits 4-7 are 0 when the product's signatures are up to date.
    fn av_up_to_date(state: Option<i64>) -> bool {
        state.map(|s| ((s >> 4) & 0xf) == 0).unwrap_or(false)
    }

    fn windows_status() -> ProtectionStatus {
        let res = powershell(WIN_SCRIPT, 30_000);
        let json = res.stdout.trim();
        let raw: Value = if json.is_empty() {
            Value::Object(Default::default())
        } else {
            serde_json::from_str(json).unwrap_or(Value::Object(Default::default()))
        };
        let raw = raw.as_object().cloned().unwrap_or_default();
        let mp = raw.get("mp").and_then(|v| v.as_object());
        let avs = as_array(raw.get("av"));
        let fw = as_array(raw.get("fw"));

        let mp_bool = |k: &str| mp.and_then(|m| m.get(k)).and_then(|v| v.as_bool()).unwrap_or(false);
        let mp_str = |k: &str| mp.and_then(|m| m.get(k)).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mp_ms = |k: &str| mp.and_then(|m| m.get(k)).and_then(|v| int_of(Some(v)));

        let av_name = |a: &Value| a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let av_state = |a: &Value| a.get("state").and_then(|v| v.as_i64());

        let third_party: Vec<&Value> = avs
            .iter()
            .filter(|a| {
                let name = av_name(a);
                !name.is_empty() && !matches("(?i)defender", &name) && av_is_on(av_state(a))
            })
            .copied()
            .collect();
        let defender_active = mp_bool("AntivirusEnabled") && !matches("(?i)passive|edr|not running", &mp_str("AMRunningMode"));

        let mut notes: Vec<String> = Vec::new();
        let mut provider = "Microsoft Defender".to_string();
        let enabled;
        let realtime: Option<bool>;
        let mut definitions_updated: Option<i64> = None;
        let mut last_scan: Option<i64> = None;

        if let Some(first) = third_party.first() {
            provider = av_name(first);
            enabled = true;
            realtime = Some(true);
            notes.push(format!("{provider} is protecting this PC"));
            notes.push(
                if av_up_to_date(av_state(first)) {
                    "Virus definitions are up to date"
                } else {
                    "Virus definitions may be out of date"
                }
                .to_string(),
            );
        } else if mp.is_some() {
            enabled = defender_active;
            realtime = Some(defender_active && mp_bool("RealTimeProtectionEnabled"));
            definitions_updated = mp_ms("SigUpdated");
            let scans: Vec<i64> = ["QuickScan", "FullScan"].iter().filter_map(|k| mp_ms(k)).collect();
            last_scan = scans.iter().copied().max();
            notes.push(if enabled { "Antivirus is on" } else { "Antivirus is off" }.to_string());
            notes.push(if realtime == Some(true) { "Real-time protection is on" } else { "Real-time protection is off" }.to_string());
            if let Some(defs) = definitions_updated {
                notes.push(format!("Virus definitions updated {}", age(defs)));
            }
            notes.push(match last_scan {
                Some(scan) => format!("Last scan {}", age(scan)),
                None => "No scan on record yet".to_string(),
            });
        } else if !avs.is_empty() {
            let any = avs.iter().find(|a| av_is_on(av_state(a))).copied().unwrap_or(avs[0]);
            // `any.name ?? provider`: only a missing value keeps the default.
            if let Some(name) = any.get("name").and_then(|v| v.as_str()) {
                provider = name.to_string();
            }
            enabled = av_is_on(av_state(any));
            realtime = Some(enabled);
            notes.push(if enabled { format!("{provider} is on") } else { format!("{provider} is off") });
        } else {
            enabled = false;
            realtime = None;
            notes.push("Could not read antivirus status".to_string());
        }

        let profiles: Vec<&Value> = fw
            .iter()
            .filter(|p| !p.get("Name").and_then(|v| v.as_str()).unwrap_or("").is_empty())
            .copied()
            .collect();
        let mut firewall: Option<bool> = None;
        let mut firewall_share = 0.0f64;
        if !profiles.is_empty() {
            let off: Vec<&&Value> = profiles
                .iter()
                .filter(|p| p.get("Enabled").and_then(|v| v.as_bool()) != Some(true))
                .collect();
            firewall = Some(off.is_empty());
            firewall_share = (profiles.len() - off.len()) as f64 / profiles.len() as f64;
            if off.is_empty() {
                notes.push("Firewall is on".to_string());
            } else if off.len() == profiles.len() {
                notes.push("Firewall is off".to_string());
            } else {
                for p in &off {
                    let name = p.get("Name").and_then(|v| v.as_str()).unwrap_or("");
                    notes.push(format!("Firewall is off for {name} networks"));
                }
            }
        } else {
            notes.push("Could not read firewall status".to_string());
        }

        let score = clamp(
            (if enabled { 35.0 } else { 0.0 })
                + (if realtime == Some(true) { 25.0 } else { 0.0 })
                + 20.0 * firewall_share
                + if let Some(first) = third_party.first() {
                    if av_up_to_date(av_state(first)) {
                        10.0
                    } else {
                        0.0
                    }
                } else {
                    freshness(definitions_updated, 3, 14, 10) as f64
                }
                + if !third_party.is_empty() {
                    10.0
                } else {
                    freshness(last_scan, 14, 45, 10) as f64
                },
        );

        ProtectionStatus {
            provider,
            enabled,
            realtime,
            firewall,
            definitions_updated,
            last_scan,
            score,
            notes,
        }
    }

    pub fn get_protection() -> ProtectionStatus {
        windows_status()
    }
}

/* ---------- macOS ---------- */

#[cfg(target_os = "macos")]
mod mac {
    use std::fs;
    use std::time::Duration;

    use super::{age, clamp, freshness, matches};
    use crate::models::ProtectionStatus;
    use crate::util::{mtime_ms, run_command};

    const XPROTECT_PLISTS: [&str; 3] = [
        "/Library/Apple/System/Library/CoreServices/XProtect.bundle/Contents/Info.plist",
        "/private/var/protected/xprotect/XProtect.bundle/Contents/Info.plist",
        "/System/Library/CoreServices/XProtect.bundle/Contents/Info.plist",
    ];

    fn run(file: &str, args: &[&str], timeout_ms: u64) -> crate::util::RunResult {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_command(file, &args, Duration::from_millis(timeout_ms))
    }

    fn xprotect() -> Option<(String, i64)> {
        let mut best: Option<(String, i64)> = None;
        for plist in XPROTECT_PLISTS {
            let Ok(meta) = fs::metadata(plist) else { continue };
            let updated = mtime_ms(&meta);
            let res = run("/usr/bin/plutil", &["-extract", "CFBundleShortVersionString", "raw", "-o", "-", plist], 5000);
            let version = if res.ok { res.stdout.trim().to_string() } else { String::new() };
            if best.as_ref().map(|b| updated > b.1).unwrap_or(true) {
                best = Some((version, updated));
            }
        }
        best
    }

    fn mac_status() -> ProtectionStatus {
        let gk = run("/usr/sbin/spctl", &["--status"], 8000);
        let fw = run("/usr/libexec/ApplicationFirewall/socketfilterfw", &["--getglobalstate"], 8000);
        let sip = run("/usr/bin/csrutil", &["status"], 8000);
        let xp = xprotect();

        let mut notes: Vec<String> = Vec::new();

        let gk_text = format!("{} {}", gk.stdout, gk.stderr);
        let gatekeeper = if matches("(?i)assessments enabled", &gk_text) {
            Some(true)
        } else if matches("(?i)assessments disabled", &gk_text) {
            Some(false)
        } else {
            None
        };
        notes.push(
            match gatekeeper {
                None => "Could not read Gatekeeper status",
                Some(true) => "Gatekeeper is on",
                Some(false) => "Gatekeeper is off",
            }
            .to_string(),
        );

        let fw_text = &fw.stdout;
        let firewall = if matches("(?i)enabled|State = [12]", fw_text) {
            Some(true)
        } else if matches("(?i)disabled|State = 0", fw_text) {
            Some(false)
        } else {
            None
        };
        notes.push(
            match firewall {
                None => "Could not read firewall status",
                Some(true) => "Firewall is on",
                Some(false) => "Firewall is off",
            }
            .to_string(),
        );

        let sip_on = if matches(r"(?i)status:\s*enabled", &sip.stdout) {
            Some(true)
        } else if matches(r"(?i)status:\s*disabled", &sip.stdout) {
            Some(false)
        } else {
            None
        };
        if let Some(on) = sip_on {
            notes.push(if on { "System Integrity Protection is on" } else { "System Integrity Protection is off" }.to_string());
        }

        match &xp {
            Some((version, updated)) => {
                let label = if version.is_empty() {
                    "XProtect".to_string()
                } else {
                    format!("XProtect {version}")
                };
                notes.push(format!("{label} updated {}", age(*updated)));
            }
            None => notes.push("Could not find XProtect".to_string()),
        }

        let enabled = xp.is_some() && gatekeeper != Some(false);
        let gate_points = if gatekeeper == Some(true) { 30.0 } else { 0.0 };
        let xp_points = if xp.is_some() { 20.0 } else { 0.0 };
        let sip_points = match sip_on {
            Some(false) => 0.0,
            Some(true) => 25.0,
            None => 12.0,
        };
        let fw_points = if firewall == Some(true) { 15.0 } else { 0.0 };
        let score = clamp(
            gate_points + xp_points + sip_points + fw_points + freshness(xp.as_ref().map(|x| x.1), 30, 90, 10) as f64,
        );

        ProtectionStatus {
            provider: "XProtect + Gatekeeper".to_string(),
            enabled,
            realtime: if xp.is_some() { Some(true) } else { None },
            firewall,
            definitions_updated: xp.as_ref().map(|x| x.1),
            last_scan: None,
            score,
            notes,
        }
    }

    pub fn get_protection() -> ProtectionStatus {
        mac_status()
    }
}

/* ---------- Public API ---------- */

pub fn get_protection() -> ProtectionStatus {
    #[cfg(windows)]
    {
        win::get_protection()
    }
    #[cfg(target_os = "macos")]
    {
        mac::get_protection()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        unknown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_formats_whole_days() {
        let now = now_ms();
        assert_eq!(age(now + 5_000), "today");
        assert_eq!(age(now - DAY_MS), "yesterday");
        assert_eq!(age(now - 2 * DAY_MS - 60_000), "2 days ago");
    }

    #[test]
    fn freshness_half_points_in_window() {
        let now = now_ms();
        assert_eq!(freshness(Some(now), 3, 14, 10), 10);
        assert_eq!(freshness(Some(now - 5 * DAY_MS), 3, 14, 10), 5);
        assert_eq!(freshness(Some(now - 40 * DAY_MS), 3, 14, 10), 0);
        assert_eq!(freshness(None, 3, 14, 10), 0);
    }
}
