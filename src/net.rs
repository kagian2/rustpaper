//! Whether the way to the internet works, and if not, where it ends: at the
//! router, or behind it. One small ping every few seconds.

use std::{
    net::Ipv4Addr,
    sync::{
        Mutex, Once,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::*,
    NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
    Networking::WinSock::{AF_INET, SOCKADDR_IN},
};

use crate::{
    island,
    live::{self, Kind},
};

static ON: AtomicBool = AtomicBool::new(false);
static GONE: Mutex<Option<live::Work>> = Mutex::new(None);

pub fn configure(on: bool) {
    static START: Once = Once::new();
    ON.store(on, SeqCst);
    if on {
        START.call_once(|| drop(crate::load::spawn(run)));
    } else {
        *GONE.lock().unwrap() = None;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Way {
    pub ip: Ipv4Addr,
    pub router: Ipv4Addr,
    pub wifi: bool,
}

/// How this PC reaches the others at home.
pub fn way() -> Option<Way> {
    unsafe {
        let mut size = 32 << 10;
        let mut room = vec![0u64; size as usize / 8];
        let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        for _ in 0..3 {
            match GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(room.as_mut_ptr() as _), &mut size) {
                0 => break,
                e if e == ERROR_BUFFER_OVERFLOW.0 => room.resize(size as usize / 8 + 1, 0),
                _ => return None,
            }
        }
        let four = |a: &windows::Win32::Networking::WinSock::SOCKET_ADDRESS| {
            let a = a.lpSockaddr as *const SOCKADDR_IN;
            (!a.is_null() && (*a).sin_family == AF_INET).then(|| Ipv4Addr::from((*a).sin_addr.S_un.S_addr.to_ne_bytes()))
        };
        let mut best: Option<(u32, Way)> = None;
        let mut next = room.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while let Some(a) = next.as_ref() {
            next = a.Next;
            // Cable or Wi-Fi, and not a tunnel.
            if a.OperStatus != IfOperStatusUp || ![6, 71].contains(&a.IfType) || a.FirstGatewayAddress.is_null() || a.FirstUnicastAddress.is_null() {
                continue;
            }
            let (Some(ip), Some(router)) = (four(&(*a.FirstUnicastAddress).Address), four(&(*a.FirstGatewayAddress).Address)) else { continue };
            if best.as_ref().is_none_or(|b| a.Ipv4Metric < b.0) {
                best = Some((a.Ipv4Metric, Way { ip, router, wifi: a.IfType == 71 }));
            }
        }
        best.map(|b| b.1)
    }
}

struct Bell(HANDLE);

impl Bell {
    /// How long the answer took, in milliseconds.
    fn ping(&self, to: Ipv4Addr) -> Option<u32> {
        let mut answer = [0u64; 16];
        let n = unsafe { IcmpSendEcho(self.0, u32::from_ne_bytes(to.octets()), c"rustpaper".as_ptr() as _, 8, None, answer.as_mut_ptr() as _, size_of_val(&answer) as u32, 1000) };
        let a = unsafe { &*(answer.as_ptr() as *const ICMP_ECHO_REPLY) };
        (n > 0 && a.Status == 0).then_some(a.RoundTripTime)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Look {
    /// The ping.
    Fine(u32),
    /// The router answers, nothing behind it does.
    Behind,
    Router,
    /// No cable and no Wi-Fi.
    Nothing,
}

#[derive(Debug, PartialEq)]
enum Say {
    Gone(Look),
    Back(Duration),
    Slow { now: u32, usual: u32 },
    Calm(u32),
}

#[derive(Default)]
struct Watch {
    usual: std::collections::VecDeque<u32>,
    bad: Vec<Look>,
    gone: Option<Duration>,
    high: u32,
    low: u32,
    slow: bool,
}

impl Watch {
    fn usually(&self) -> u32 {
        let mut all: Vec<u32> = self.usual.iter().copied().collect();
        all.sort_unstable();
        all.get(all.len() / 2).copied().unwrap_or(0)
    }

    /// `at` is when this was seen.
    fn see(&mut self, l: Look, at: Duration) -> Option<Say> {
        let Look::Fine(ping) = l else {
            self.bad.push(l);
            // Where nothing ever answered, pings are not let through.
            if self.gone.is_none() && self.bad.len() >= 3 && self.usual.len() >= 3 {
                self.gone = Some(at);
                (self.slow, self.high, self.low) = (false, 0, 0);
                return Some(Say::Gone(l));
            }
            return None;
        };
        self.bad.clear();
        if let Some(t) = self.gone.take() {
            return Some(Say::Back(at.saturating_sub(t)));
        }
        let usual = self.usually();
        let high = self.usual.len() >= 20 && ping > (usual * 5 / 2).max(usual + 60);
        (self.high, self.low) = if high { (self.high + 1, 0) } else { (0, self.low + 1) };
        if !high {
            self.usual.push_back(ping);
            if self.usual.len() > 100 {
                self.usual.pop_front();
            }
        }
        if !self.slow && self.high >= 4 {
            self.slow = true;
            return Some(Say::Slow { now: ping, usual });
        }
        // It may be like this from now on.
        if self.slow && (self.low >= 5 || self.high >= 100) {
            self.slow = false;
            if self.high > 0 {
                self.usual.clear();
                return None;
            }
            return Some(Say::Calm(usual));
        }
        None
    }

    fn worried(&self) -> bool {
        self.gone.is_some() || !self.bad.is_empty() || self.slow || self.high > 0
    }
}

fn look(b: &Bell, way: Option<&Way>) -> Look {
    let Some(w) = way else { return Look::Nothing };
    for far in [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)] {
        if let Some(p) = b.ping(far) {
            return Look::Fine(p);
        }
    }
    if b.ping(w.router).is_some() { Look::Behind } else { Look::Router }
}

fn words(l: Look, wifi: bool) -> (&'static str, &'static str) {
    match (l, wifi) {
        (Look::Nothing, _) => ("No network", "No cable and no Wi-Fi is connected"),
        (Look::Router, true) => ("Your router does not answer", "Check the Wi-Fi or the router"),
        (Look::Router, false) => ("Your router does not answer", "Check the cable or the router"),
        _ => ("The internet is gone", "Your router is fine, it is behind it"),
    }
}

fn run() {
    let Ok(h) = (unsafe { IcmpCreateFile() }) else { return };
    let (bell, began) = (Bell(h), Instant::now());
    let (mut watch, mut home) = (Watch::default(), None::<Way>);
    loop {
        if !ON.load(SeqCst) {
            std::thread::sleep(Duration::from_secs(3));
            watch = Watch::default();
            continue;
        }
        let way = way();
        if way.is_some() && way != home {
            // Another network has another ping.
            if home.is_some() && watch.gone.is_none() {
                watch.usual.clear();
            }
            home = way.clone();
        }
        let said = watch.see(look(&bell, way.as_ref()), began.elapsed());
        match said {
            Some(Say::Gone(l)) => {
                let (title, about) = words(l, home.as_ref().is_some_and(|w| w.wifi));
                log::info!("net: {title}");
                live::tell(Kind::Net, title, about, None);
                *GONE.lock().unwrap() = Some(live::Work::of(Kind::Net, title, "0:00"));
            }
            Some(Say::Back(t)) => {
                *GONE.lock().unwrap() = None;
                live::tell(Kind::Net, "The internet is back", format!("It was gone for {}", live::long(t)), None);
            }
            Some(Say::Slow { now, usual }) => live::tell(Kind::Net, "Your ping jumped", format!("{now} ms, it is usually {usual}"), None),
            Some(Say::Calm(p)) => live::tell(Kind::Net, "Your ping is normal again", format!("{p} ms"), None),
            None => {}
        }
        if let (Some(t), Some(w)) = (watch.gone, GONE.lock().unwrap().as_ref()) {
            w.at(live::long(began.elapsed() - t), None);
            island::poke();
        }
        std::thread::sleep(Duration::from_millis(if watch.worried() { 1000 } else { 4000 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_what_is_wrong_once() {
        let mut w = Watch::default();
        let mut t = 0;
        let mut see = |w: &mut Watch, l, n: usize| {
            (0..n).filter_map(|_| {
                t += 1;
                w.see(l, Duration::from_secs(t))
            }).collect::<Vec<_>>()
        };
        // Where pings are blocked nothing is ever said.
        assert_eq!(see(&mut w, Look::Behind, 30), []);
        assert_eq!(see(&mut w, Look::Fine(20), 30), []);
        // One that is lost is nothing.
        assert_eq!(see(&mut w, Look::Router, 1), []);
        assert_eq!(see(&mut w, Look::Fine(22), 1), []);
        assert_eq!(see(&mut w, Look::Behind, 10), [Say::Gone(Look::Behind)]);
        assert_eq!(see(&mut w, Look::Fine(20), 3), [Say::Back(Duration::from_secs(8))]);
        assert_eq!(see(&mut w, Look::Fine(190), 12), [Say::Slow { now: 190, usual: 20 }]);
        assert_eq!(see(&mut w, Look::Fine(21), 12), [Say::Calm(20)]);
        // Small ones may triple without anybody noticing.
        assert_eq!(see(&mut w, Look::Fine(60), 12), []);
    }

    #[test]
    fn a_ping_comes_back() {
        let b = Bell(unsafe { IcmpCreateFile() }.unwrap());
        assert!(b.ping(Ipv4Addr::LOCALHOST).is_some());
        // Kept for examples, so nobody has it.
        assert_eq!(b.ping(Ipv4Addr::new(192, 0, 2, 1)), None);
        println!("wifi: {:?}", way().map(|w| w.wifi));
    }
}
