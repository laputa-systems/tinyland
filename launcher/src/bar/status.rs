//! What the bar says about the machine. Each source wakes the bar when it changes, except the battery, which is read
//! once a minute.
use super::zone;
use alsa_io::{Level, Mixer};
use rustix::fd::OwnedFd;
use rustix::net::{netlink, AddressFamily, RecvFlags, SocketFlags, SocketType};
use rustix::time::{Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec};
use std::fs;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MINUTE: u64 = 60;
/// RTMGRP_LINK, RTMGRP_IPV4_ROUTE and RTMGRP_IPV6_ROUTE of <linux/rtnetlink.h>.
const LINKS_AND_ROUTES: u32 = 0x1 | 0x40 | 0x400;
/// RTF_UP and RTF_REJECT of <linux/route.h>.
const ROUTE_UP: u32 = 0x1;
const ROUTE_REJECT: u32 = 0x200;

/// A timer for each full minute that also ends when the time is set or the machine wakes up.
pub struct Clock(OwnedFd);

impl Clock {
    pub fn new() -> Result<Self, String> {
        let timer = rustix::time::timerfd_create(TimerfdClockId::Realtime, TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK);
        timer.map(Clock).map_err(|error| format!("clock: {error}"))
    }

    /// Waits for the next full minute and returns the local time now. The zone is read each time, so a new one shows
    /// within a minute.
    pub fn next(&self, root: &Path) -> Result<String, String> {
        let set = |now: u64| {
            let next = Timespec { tv_sec: ((now / MINUTE + 1) * MINUTE) as i64, tv_nsec: 0 };
            let once = Itimerspec { it_interval: Timespec { tv_sec: 0, tv_nsec: 0 }, it_value: next };
            let flags = TimerfdTimerFlags::ABSTIME | TimerfdTimerFlags::CANCEL_ON_SET;
            rustix::time::timerfd_settime(&self.0, flags, &once).map(|_| ())
        };
        let read = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs();
        let now = set_timer(read, set).map_err(|error| format!("clock: {error}"))?;
        Ok(time_of_day(now, fs::read(root.join("etc/localtime")).ok().as_deref()))
    }
}

/// Reads the time and sets a timer from it. Returns that time.
///
/// Setting the timer is also where the kernel reports that the clock was changed. The timer runs all the same, but the
/// time may be from before the change, so it is read again. If the clock changes once more meanwhile, the timer is left
/// as it is until its next end.
fn set_timer(read: impl Fn() -> u64, mut set: impl FnMut(u64) -> rustix::io::Result<()>) -> rustix::io::Result<u64> {
    let now = read();
    match set(now) {
        Err(rustix::io::Errno::CANCELED) => {}
        result => return result.map(|()| now),
    }
    let now = read();
    match set(now) {
        Err(rustix::io::Errno::CANCELED) => Ok(now),
        result => result.map(|()| now),
    }
}

/// The time in a zone, or in UTC and named so when there is no file that tells the zone.
fn time_of_day(since_epoch: u64, zone: Option<&[u8]>) -> String {
    let now = since_epoch as i64;
    let offset = zone.and_then(|file| zone::offset(file, now));
    let minutes = now.saturating_add(offset.unwrap_or(0)).div_euclid(MINUTE as i64);
    format!("{:02}:{:02}{}", (minutes / 60).rem_euclid(24), minutes.rem_euclid(60), if offset.is_none() { " UTC" } else { "" })
}

impl AsFd for Clock {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// Reports from the kernel that a link or a route has changed.
pub struct NetworkChanges(OwnedFd);

impl NetworkChanges {
    pub fn new() -> Result<Self, String> {
        let open = || {
            let socket = rustix::net::socket_with(AddressFamily::NETLINK, SocketType::RAW, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
            rustix::net::bind(&socket, &netlink::SocketAddrNetlink::new(0, LINKS_AND_ROUTES))?;
            Ok(NetworkChanges(socket))
        };
        open().map_err(|error: rustix::io::Errno| format!("network changes: {error}"))
    }

    /// Takes all reports. What they say is read elsewhere, so lost ones do not matter.
    pub fn take(&self) {
        let mut report = [0; 8192];
        while !matches!(rustix::net::recv(&self.0, &mut report, RecvFlags::empty()), Err(error) if error != rustix::io::Errno::NOBUFS && error != rustix::io::Errno::INTR) {}
    }
}

impl AsFd for NetworkChanges {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// The interfaces that default routes use, best first in each address family.
fn default_routes(ipv4: &str, ipv6: &str) -> Vec<String> {
    let hex = |text: &str| u32::from_str_radix(text, 16).ok();
    let usable = |flags: &str| hex(flags).is_some_and(|flags| flags & (ROUTE_UP | ROUTE_REJECT) == ROUTE_UP);
    let mut found: Vec<(bool, u32, &str)> = Vec::new();
    for line in ipv4.lines() {
        if let [interface, "00000000", _, flags, _, _, metric, "00000000", ..] = line.split_whitespace().collect::<Vec<_>>()[..] {
            if usable(flags) {
                found.push((false, metric.parse().unwrap_or(u32::MAX), interface));
            }
        }
    }
    for line in ipv6.lines() {
        if let [network, "00", _, _, _, metric, _, _, flags, interface] = line.split_whitespace().collect::<Vec<_>>()[..] {
            if usable(flags) && network.bytes().all(|digit| digit == b'0') {
                found.push((true, hex(metric).unwrap_or(u32::MAX), interface));
            }
        }
    }
    found.sort();
    found.into_iter().map(|(_, _, interface)| interface.to_string()).collect()
}

/// The kind of link that the default route uses, or `Offline`.
pub fn network(root: &Path) -> String {
    let read = |path: &str| fs::read_to_string(root.join(path)).unwrap_or_default();
    let routes = default_routes(&read("proc/net/route"), &read("proc/net/ipv6_route"));
    let link = |interface: &str| root.join("sys/class/net").join(interface);
    let carries = |interface: &String| fs::read_to_string(link(interface).join("carrier")).is_ok_and(|carrier| carrier.trim() == "1");
    let Some(interface) = routes.into_iter().find(carries) else { return "Offline".into() };
    if link(&interface).join("phy80211").exists() {
        "Wi-Fi".into()
    } else if link(&interface).join("device").exists() {
        "Wired".into()
    } else {
        interface
    }
}

/// The charge of the machine's own batteries, if it has any.
pub fn battery(root: &Path) -> Option<String> {
    let read = |supply: &Path, name: &str| fs::read_to_string(supply.join(name)).ok().map(|text| text.trim().to_string());
    let (mut charges, mut charging) = (Vec::new(), false);
    for supply in fs::read_dir(root.join("sys/class/power_supply")).ok()?.flatten().map(|entry| entry.path()) {
        let own = read(&supply, "type").as_deref() == Some("Battery") && read(&supply, "scope").as_deref() != Some("Device");
        let charge = read(&supply, "capacity").and_then(|charge| charge.parse::<u32>().ok()).filter(|_| own);
        if let Some(charge) = charge {
            charges.push(charge.min(100));
            charging |= read(&supply, "status").as_deref() == Some("Charging");
        }
    }
    let average = charges.iter().sum::<u32>().checked_div(charges.len() as u32)?;
    Some(format!("Battery {average}%{}", if charging { ", charging" } else { "" }))
}

fn describe_volume(level: Level, switch: Option<Level>) -> Option<String> {
    if switch.is_some_and(|switch| switch.value == 0) {
        return Some("Muted".into());
    }
    let (above, range) = (level.value.checked_sub(level.min)?, level.max.checked_sub(level.min).filter(|range| *range > 0)?);
    Some(format!("Volume {}%", (above as f64 * 100.0 / range as f64).round()))
}

/// The `Master` control of a sound card.
pub struct Volume {
    device: Option<PathBuf>,
    mixer: Option<Mixer>,
}

impl Volume {
    pub fn new(device: Option<PathBuf>) -> Self {
        Volume { device, mixer: None }
    }

    /// Opens the card if it is not open yet. It may appear later than the bar.
    pub fn open(&mut self) {
        if self.mixer.is_none() {
            self.mixer = self.device.as_ref().and_then(|device| Mixer::open(device).ok());
        }
    }

    pub fn take_changes(&mut self) {
        if self.mixer.as_mut().is_some_and(|mixer| mixer.take_changes().is_err()) {
            self.mixer = None;
        }
    }

    pub fn read(&self) -> Option<String> {
        let mixer = self.mixer.as_ref()?;
        describe_volume(mixer.read("Master Playback Volume").ok()?, mixer.read("Master Playback Switch").ok())
    }

    pub fn changes(&self) -> Option<BorrowedFd<'_>> {
        self.mixer.as_ref().map(AsFd::as_fd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTES: &str = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n";

    fn machine(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        root
    }

    #[test]
    fn the_time_is_local_and_only_without_a_zone_in_utc() {
        for file in [None, Some(&b""[..]), Some(b"UTC"), Some(b"TZif2")] {
            assert_eq!([0, 1_798_041_599, 1_798_041_600].map(|now| time_of_day(now, file)), ["00:00 UTC", "15:59 UTC", "16:00 UTC"], "{file:?}");
        }
        for (rule, expected) in [("UTC0", "15:59"), ("IST-5:30", "21:29"), ("<+1245>-12:45", "04:44"), ("NST3:30", "12:29")] {
            assert_eq!(time_of_day(1_798_041_599, Some(&zone::tests::slim(&[], rule))), expected, "{rule}");
        }
        assert_eq!(time_of_day(0, Some(&zone::tests::slim(&[], "EST5"))), "19:00", "the day before");
    }

    #[test]
    fn a_zone_that_changes_shows_with_the_next_time() {
        let (root, clock) = (tempfile::tempdir().unwrap(), Clock::new().unwrap());
        let shown = || clock.next(root.path()).unwrap();
        assert!(shown().ends_with(" UTC"));
        fs::create_dir(root.path().join("etc")).unwrap();
        let link = root.path().join("etc/localtime");
        let minute = |time: &str| time[..2].parse::<u32>().unwrap() * 60 + time[3..5].parse::<u32>().unwrap();
        for (name, rule, east) in [("Kolkata", "IST-5:30", 330), ("Kathmandu", "<+0545>-5:45", 345)] {
            fs::write(root.path().join(name), zone::tests::slim(&[], rule)).unwrap();
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink(root.path().join(name), &link).unwrap();
            let utc = time_of_day(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(), None);
            let (shown, ahead) = (shown(), |time: &str| (minute(time) + 1440 - minute(&utc)) % 1440);
            assert!(!shown.contains("UTC") && [east, east + 1].contains(&ahead(&shown)), "{name}: {shown}, {utc}");
        }
    }

    #[test]
    fn the_clock_is_quiet_until_the_next_minute() {
        let clock = Clock::new().unwrap();
        clock.next(Path::new("/")).unwrap();
        let left = rustix::time::timerfd_gettime(&clock).unwrap().it_value;
        assert!(left.tv_sec < 60 && (left.tv_sec, left.tv_nsec) != (0, 0));
    }

    /// The kernel's answers are played, because only root may set the clock.
    #[test]
    fn a_changed_clock_is_read_again_and_does_not_end_the_bar() {
        use rustix::io::Errno;
        let set = |answers: &[rustix::io::Result<()>]| {
            let (reads, mut given) = (std::cell::Cell::new(0), Vec::new());
            let read = || reads.replace(reads.get() + 1) + 1;
            let result = set_timer(read, |now| {
                given.push(now);
                answers[given.len() - 1]
            });
            (result, given)
        };
        assert_eq!(set(&[Ok(())]), (Ok(1), vec![1]));
        assert_eq!(set(&[Err(Errno::CANCELED), Ok(())]), (Ok(2), vec![1, 2]));
        assert_eq!(set(&[Err(Errno::CANCELED), Err(Errno::CANCELED)]), (Ok(2), vec![1, 2]), "a clock that keeps changing is not chased");
        assert_eq!(set(&[Err(Errno::INVAL)]), (Err(Errno::INVAL), vec![1]));
        assert_eq!(set(&[Err(Errno::CANCELED), Err(Errno::INVAL)]), (Err(Errno::INVAL), vec![1, 2]));
    }

    #[test]
    fn the_network_is_the_link_of_the_best_default_route_that_carries() {
        let route = |interface: &str, destination: &str, flags: &str, metric: u32| format!("{interface}\t{destination}\t0202000A\t{flags}\t0\t0\t{metric}\t{destination}\t0\t0\t0\n");
        let table = format!("{ROUTES}{}{}{}", route("eth0", "00000000", "0003", 200), route("wlan0", "00000000", "0003", 100), route("tun0", "0000000A", "0001", 0));
        let both = [("proc/net/route", table.as_str()), ("sys/class/net/eth0/device/x", ""), ("sys/class/net/wlan0/phy80211/x", ""), ("sys/class/net/wlan0/device/x", "")];
        let with = |wired: &'static str, wireless: &'static str| network(machine(&[&both[..], &[("sys/class/net/eth0/carrier", wired), ("sys/class/net/wlan0/carrier", wireless)]].concat()).path());
        assert_eq!((with("1\n", "1\n"), with("1\n", "0\n"), with("0\n", "0\n")), ("Wi-Fi".into(), "Wired".into(), "Offline".into()));
        assert_eq!(network(machine(&[]).path()), "Offline");
    }

    #[test]
    fn an_ipv6_route_counts_and_a_rejecting_one_does_not() {
        let zeros = "0".repeat(32);
        let route = |interface: &str, flags: &str| format!("{zeros} 00 {zeros} 00 {zeros} 00000400 00000001 00000000 {flags} {interface}\n");
        assert_eq!(default_routes("", &format!("{}{}", route("lo", "00200200"), route("tun0", "00450003"))), ["tun0"]);
        assert_eq!(network(machine(&[("proc/net/ipv6_route", &route("tun0", "00450003")), ("sys/class/net/tun0/carrier", "1")]).path()), "tun0");
    }

    #[test]
    fn a_battery_is_shown_only_when_the_machine_has_one() {
        let supply = |name: &str, kind: &str, charge: &str, status: &str| [("type", kind), ("capacity", charge), ("status", status)].map(|(file, text)| (format!("sys/class/power_supply/{name}/{file}"), format!("{text}\n")));
        let shown = |supplies: &[[(String, String); 3]]| {
            let files: Vec<(&str, &str)> = supplies.iter().flatten().map(|(name, text)| (name.as_str(), text.as_str())).collect();
            battery(machine(&files).path())
        };
        assert_eq!(battery(machine(&[]).path()), None);
        assert_eq!(shown(&[supply("AC", "Mains", "", "")]), None);
        assert_eq!(shown(&[supply("AC", "Mains", "", ""), supply("BAT0", "Battery", "57", "Discharging")]).as_deref(), Some("Battery 57%"));
        assert_eq!(shown(&[supply("BAT0", "Battery", "100", "Full"), supply("BAT1", "Battery", "50", "Charging")]).as_deref(), Some("Battery 75%, charging"));
        let mouse = machine(&[("sys/class/power_supply/mouse/type", "Battery"), ("sys/class/power_supply/mouse/capacity", "80"), ("sys/class/power_supply/mouse/scope", "Device\n")]);
        assert_eq!(battery(mouse.path()), None);
    }

    #[test]
    fn the_volume_is_a_share_of_its_range_or_muted() {
        let level = |value| Level { value, min: 0, max: 255 };
        let switch = |value| Some(Level { value, min: 0, max: 1 });
        assert_eq!(describe_volume(level(115), None).as_deref(), Some("Volume 45%"));
        assert_eq!(describe_volume(level(255), switch(1)).as_deref(), Some("Volume 100%"));
        assert_eq!(describe_volume(level(115), switch(0)).as_deref(), Some("Muted"));
        assert_eq!(describe_volume(Level { value: 0, min: 0, max: 0 }, None), None);
    }

    #[test]
    fn reports_of_network_changes_can_be_awaited_and_taken() {
        NetworkChanges::new().unwrap().take();
    }
}
