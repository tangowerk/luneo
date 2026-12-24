//! Strip status (load meters, clock) and the built-in `needs` items derived from the system
//! state (battery low, VPN lost, no network). Load and clock are sampled only while the
//! panel is visible; battery and network arrive as D-Bus signals (`sysbus`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use calloop::RegistrationToken;

use crate::app::App;
use crate::items::{self, Added, Item, Urgency};

/// "No network" is reported only after the state stayed disconnected this long.
const NO_NET_GRACE: Duration = Duration::from_secs(5);

#[derive(Default, Clone, Copy, Debug)]
pub struct Meter {
    /// 0..1
    pub value: f32,
}

#[derive(Default, Clone)]
pub struct Load {
    pub cpu: Meter,
    pub ram: Meter,
    pub gpu: Option<Meter>,
    /// Online CPUs.
    pub cores: usize,
    /// RAM in use and in total, GB.
    pub ram_gb: (f32, f32),
    /// Claude Code's subscription limits as `luneo claude-statusline` last saw them (B-096).
    pub claude: Option<luneo_proto::claude::Limits>,
    prev_cpu: Option<(u64, u64)>,
    gpu_path: Option<Option<PathBuf>>,
}

impl Load {
    /// Reads /proc/stat (delta since the last sample), /proc/meminfo and the GPU busy file.
    pub fn sample(&mut self) {
        if let Ok(s) = std::fs::read_to_string("/proc/stat")
            && let Some(line) = s.lines().next()
        {
            let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            if v.len() >= 5 {
                let idle = v[3] + v[4];
                let total: u64 = v.iter().take(8).sum();
                if let Some((pi, pt)) = self.prev_cpu
                    && total > pt
                {
                    self.cpu.value = 1.0 - (idle.saturating_sub(pi)) as f32 / (total - pt) as f32;
                }
                self.prev_cpu = Some((idle, total));
            }
        }
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            let kb = |key: &str| {
                s.lines()
                    .find(|l| l.starts_with(key))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|v| v.parse::<f32>().ok())
            };
            if let (Some(t), Some(a)) = (kb("MemTotal:"), kb("MemAvailable:")) {
                self.ram.value = (1.0 - a / t).clamp(0.0, 1.0);
                self.ram_gb = ((t - a) / 1048576.0, t / 1048576.0);
            }
        }
        if self.cores == 0 {
            self.cores = std::thread::available_parallelism().map_or(0, |n| n.get());
        }
        self.claude = std::fs::read_to_string(luneo_proto::claude::limits_path()).ok().and_then(|t| serde_json::from_str(&t).ok());
        let path = self.gpu_path.get_or_insert_with(find_gpu);
        self.gpu = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.trim().parse::<f32>().ok())
            .map(|v| Meter { value: (v / 100.0).clamp(0.0, 1.0) });
    }

    /// The next sample gives a CPU value (it needs an earlier one to compare with).
    pub fn has_baseline(&self) -> bool {
        self.prev_cpu.is_some()
    }

    /// Forget the CPU baseline (the next sample after a pause would average over the pause).
    pub fn reset(&mut self) {
        self.prev_cpu = None;
    }
}

/// First DRM card with a `gpu_busy_percent` (amdgpu).
fn find_gpu() -> Option<PathBuf> {
    let mut cards: Vec<PathBuf> = std::fs::read_dir("/sys/class/drm")
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("card") && !n.contains('-')))
        .map(|p| p.join("device/gpu_busy_percent"))
        .filter(|p| p.exists())
        .collect();
    cards.sort();
    cards.into_iter().next()
}

/// Local time as `Wed 2 Dec  10:52` (the mockup's format) and seconds into the minute.
pub fn clock() -> (String, u32) {
    // SAFETY: time/localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let s = format!(
        "{} {} {}  {:02}:{:02}",
        DAYS[tm.tm_wday.clamp(0, 6) as usize],
        tm.tm_mday,
        MONTHS[tm.tm_mon.clamp(0, 11) as usize],
        tm.tm_hour,
        tm.tm_min
    );
    (s, tm.tm_sec.clamp(0, 60) as u32)
}

/// Built-in needs bookkeeping.
#[derive(Default)]
pub struct Builtin {
    /// VPNs seen up this session.
    vpn_seen: HashSet<String>,
    no_net_timer: Option<RegistrationToken>,
}

/// Adds an item and shows it as toast when it is new (or got urgent).
pub fn add_item(app: &mut App, item: Item) -> String {
    let (id, added) = app.core.items.add(item);
    let toast = matches!(added, Added::New | Added::Replaced { escalated: true });
    app.items_changed(toast.then_some(id.as_str()));
    id
}

pub fn items_changed(app: &mut App) {
    app.items_changed(None);
}

pub(crate) fn set(app: &mut App, id: &str, item: Option<Item>) {
    match item {
        Some(new) => {
            let same = app
                .core
                .items
                .get(id)
                .is_some_and(|o| o.title == new.title && o.body == new.body && o.urgency == new.urgency);
            if !same {
                add_item(app, new);
            }
        }
        None => {
            if app.core.items.remove(id).is_some() {
                items_changed(app);
            }
        }
    }
}

fn hm(secs: i64) -> String {
    format!("{}:{:02}", secs / 3600, secs / 60 % 60)
}

/// Battery, network or VPN changed (from `sysbus`).
pub fn sys_changed(app: &mut App) {
    crate::power::sync(app);
    let Some(sb) = &app.core.sysbus else { return };
    let st = sb.state.clone();
    let cfg = app.core.config.panel.clone();

    // Battery low.
    let bat = st.battery.as_ref().filter(|b| !b.plugged && b.percent <= cfg.battery_low).map(|b| {
        let urgent = b.percent <= cfg.battery_critical;
        let left = if b.time_to_empty > 0 { format!(" · {} left", hm(b.time_to_empty)) } else { String::new() };
        let title = if urgent { "Battery critical" } else { "Battery low" };
        items::needs("battery", "battery", title, format!("{} %{left}", b.percent), if urgent { Urgency::Urgent } else { Urgency::Normal })
    });
    set(app, "battery", bat);

    // VPN lost: a VPN that was up this session is gone or down.
    let filter = |name: &str| cfg.vpn_devices.is_empty() || cfg.vpn_devices.iter().any(|d| d == name);
    let mut lost = Vec::new();
    for v in st.vpns.iter().filter(|v| filter(&v.name)) {
        if v.up {
            app.core.builtin.vpn_seen.insert(v.name.clone());
            set(app, &format!("vpn.{}", v.name), None);
        }
    }
    for name in app.core.builtin.vpn_seen.clone() {
        if !st.vpns.iter().any(|v| v.name == name && v.up) {
            lost.push(name);
        }
    }
    for name in lost {
        app.core.builtin.vpn_seen.remove(&name);
        let mut it = items::needs(&format!("vpn.{name}"), "vpn", "VPN disconnected", name.clone(), Urgency::Normal);
        it.dismissable = true;
        set(app, &format!("vpn.{name}"), Some(it));
    }

    // No network, after a grace time (reconnects pass through "disconnected").
    let offline = st.net.as_ref().is_some_and(|n| !n.unknown() && !n.connected());
    if !offline {
        if let Some(t) = app.core.builtin.no_net_timer.take() {
            app.handle().remove(t);
        }
        set(app, "network", None);
    } else if app.core.items.get("network").is_none() && app.core.builtin.no_net_timer.is_none() {
        app.core.builtin.no_net_timer = app
            .handle()
            .insert_source(Timer::from_duration(NO_NET_GRACE), |_, _, app: &mut App| {
                app.core.builtin.no_net_timer = None;
                let still = app
                    .core
                    .sysbus
                    .as_ref()
                    .and_then(|s| s.state.net.as_ref())
                    .is_some_and(|n| !n.unknown() && !n.connected());
                if still {
                    // The usual cause after plugging in a dock: its network adapter isn't there yet.
                    let body = match app.core.network.as_ref() {
                        Some(n) if crate::network::wired_missing(&n.radio, &n.saved) => "No wired adapter found yet: a dock can take a minute to report it",
                        _ => "Not connected",
                    };
                    let mut it = items::needs("network", "network", "No network", body, Urgency::Normal);
                    it.target = Some(items::Target::Run("panel.show".into(), serde_json::json!({ "mode": "network" })));
                    it.action = Some("Connect".into());
                    set(app, "network", Some(it));
                }
                TimeoutAction::Drop
            })
            .ok();
    }
    app.status_changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_has_time() {
        let (s, sec) = clock();
        assert!(s.contains(':') && sec <= 60, "{s}");
    }

    #[test]
    fn load_samples() {
        let mut l = Load::default();
        l.sample();
        std::thread::sleep(Duration::from_millis(50));
        l.sample();
        assert!((0.0..=1.0).contains(&l.cpu.value));
        assert!(l.ram.value > 0.0);
    }
}
