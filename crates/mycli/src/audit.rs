//! `/audit`: which traffic left the local lab, and which process sent it.
//!
//! Reporting only. `dumpcap` records every packet that crosses the lab boundary
//! and `tshark` decodes names from it; a sampler of open sockets supplies the
//! process, which a packet does not carry. Sampling alone would miss short
//! connections, so without a capture the report says it is incomplete.

use crate::config::{AuditConfig, Config};
use crate::ui::{self, ACCENT, BOLD, DIM, GREEN, RED, RESET, YELLOW};
use anyhow::{bail, ensure, Result};
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::net::IpAddr;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ─── Addresses and filters ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
struct Net { addr: IpAddr, bits: u8 }

fn plain(ip: IpAddr) -> IpAddr { ip.to_canonical() }

impl Net {
    fn parse(text: &str) -> Option<Self> {
        let (addr, bits) = match text.split_once('/') {
            Some((addr, bits)) => (addr.parse::<IpAddr>().ok()?, Some(bits.parse::<u8>().ok()?)),
            None => (text.parse::<IpAddr>().ok()?, None),
        };
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(max);
        (bits <= max).then_some(Self { addr, bits })
    }
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, plain(ip)) {
            (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a) ^ u32::from(b)).checked_shr(32 - self.bits as u32).unwrap_or(0) == 0,
            (IpAddr::V6(a), IpAddr::V6(b)) => (u128::from(a) ^ u128::from(b)).checked_shr(128 - self.bits as u32).unwrap_or(0) == 0,
            _ => false,
        }
    }
}

/// Private, loopback, link-local and multicast ranges: this machine, the LAN
/// and lab VPNs. The packet filter and the classification both use this list.
const LAB: &[&str] = &[
    "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8", "169.254.0.0/16", "0.0.0.0/8", "224.0.0.0/4",
    "255.255.255.255/32", "::1/128", "::/128", "fe80::/10", "fc00::/7", "ff00::/8",
];

/// Everything except packets with both ends in the lab; DNS always, for names.
fn packet_filter() -> String {
    let side = |dir: &str| LAB.iter().map(|net| format!("{} {dir} net {net}", if net.contains(':') { "ip6" } else { "ip" }))
        .collect::<Vec<_>>().join(" or ");
    format!("(ip or ip6) and (not (({}) and ({})) or port 53)", side("src"), side("dst"))
}

#[derive(Debug, Clone, Default, PartialEq)]
enum Filter { #[default] All, Only(Vec<String>), Except(Vec<String>) }

impl Filter {
    /// `[only|except] <address>...`; a bare address means only.
    fn parse(words: &[&str]) -> Result<Self> {
        let (except, list) = match words {
            [] | ["all"] => return Ok(Self::All),
            ["only", list @ ..] => (false, list),
            ["except", list @ ..] => (true, list),
            list => (false, list),
        };
        ensure!(!list.is_empty(), "Name at least one address, network or host");
        for item in list {
            let host = item.contains('.') && !item.contains('/')
                && item.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
                // A mistyped address must not become a host name that never matches.
                && item.chars().any(|c| c.is_ascii_alphabetic());
            ensure!(host || Net::parse(item).is_some(), "'{item}' is not an address, network or host name");
        }
        let list = list.iter().map(|s| s.to_ascii_lowercase()).collect();
        Ok(if except { Self::Except(list) } else { Self::Only(list) })
    }
    fn shows(&self, ip: IpAddr, host: &str) -> bool {
        let hit = |list: &[String]| list.iter().any(|item| match Net::parse(item) {
            Some(net) => net.contains(ip),
            None => under(host, item),
        });
        match self { Self::All => true, Self::Only(list) => hit(list), Self::Except(list) => !hit(list) }
    }
    fn describe(&self) -> Option<String> {
        match self {
            Self::All => None,
            Self::Only(list) => Some(format!("only {}", list.join(", "))),
            Self::Except(list) => Some(format!("all except {}", list.join(", "))),
        }
    }
}

const DEFAULT_LIMIT: Duration = Duration::from_secs(600);

/// `90s`, `30m`, `2h`, or plain minutes; `0` means until stopped.
fn duration(text: &str) -> Option<Option<Duration>> {
    let (digits, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len()));
    let unit = match unit { "s" => 1, "m" | "min" | "" => 60, "h" => 3600, _ => return None };
    let seconds = digits.parse::<u64>().ok()?.checked_mul(unit)?;
    // A week is already far beyond a session.
    (seconds <= 7 * 86400).then_some((seconds > 0).then(|| Duration::from_secs(seconds)))
}

/// `host` is `domain` or below it.
fn under(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

// ─── Classes ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class { Telemetry, Anthropic, OpenAi, Google, Other, Expected }

impl Class {
    fn of(host: &str) -> Self {
        // Published by Anthropic. Names a connection that was already open.
        const ANTHROPIC: &str = "160.79.104.0/21";
        if let Ok(ip) = host.parse() {
            return if Net::parse(ANTHROPIC).is_some_and(|net| net.contains(ip)) { Self::Anthropic } else { Self::Other };
        }
        const HOSTS: &[(Class, &[&str])] = &[
            (Class::Telemetry, &["datadoghq.com", "datadoghq.eu", "sentry.io", "statsig.com", "statsigapi.net", "growthbook.io",
                "segment.io", "segment.com", "mixpanel.com", "amplitude.com", "posthog.com", "google-analytics.com",
                "googletagmanager.com", "app-measurement.com", "crashlytics.com", "featuregates.org", "bugsnag.com", "honeycomb.io",
                "nr-data.net", "applicationinsights.azure.com", "events.data.microsoft.com"]),
            (Class::Anthropic, &["anthropic.com", "claude.ai", "claude.com"]),
            (Class::OpenAi, &["openai.com", "chatgpt.com", "oaistatic.com", "oaiusercontent.com"]),
            (Class::Google, &["google.com", "googleapis.com", "gstatic.com", "googleusercontent.com", "goog", "google.dev", "1e100.net"]),
        ];
        HOSTS.iter().find(|(_, list)| list.iter().any(|d| under(host, d))).map_or(Self::Other, |(class, _)| *class)
    }
    fn flagged(self) -> bool { !matches!(self, Self::Other | Self::Expected) }
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Telemetry => ("TELEMETRY", RED), Self::Anthropic => ("ANTHROPIC", RED), Self::OpenAi => ("OPENAI", RED),
            Self::Google => ("GOOGLE", RED), Self::Other => ("OTHER", YELLOW), Self::Expected => ("EXPECTED", GREEN),
        }
    }
}

// ─── Record ─────────────────────────────────────────────────────────────────

/// Where a process belongs, most relevant first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Origin { Mycli, Command(String), Unknown, Other }

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Owner { origin: Origin, name: String }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Proto { Tcp, Udp, Other }

#[derive(Debug)]
struct Flow {
    proto: Proto, local_port: u16, remote: IpAddr, port: u16,
    sent: u64, received: u64, last: Instant, seen: chrono::DateTime<chrono::Local>,
    name: Option<String>, owner: Option<Owner>,
}

#[derive(Default)]
struct Record {
    flows: Vec<Flow>,
    index: HashMap<(Proto, u16, IpAddr, u16), usize>,
    /// Latest name each address was looked up under.
    names: HashMap<IpAddr, String>,
    lookups: BTreeMap<String, u64>,
    /// Sockets open now, by protocol and local port.
    open: HashMap<(Proto, u16), Owner>,
    inside: BTreeSet<(Owner, String)>,
    own: HashSet<IpAddr>,
    lab: Vec<Net>,
    expected: Vec<String>,
}

impl Record {
    fn in_lab(&self, ip: IpAddr) -> bool { self.lab.iter().any(|net| net.contains(ip)) }

    /// One line of tshark output; see [`FIELDS`].
    fn packet(&mut self, line: &str, now: Instant) {
        let fields: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        if fields.len() != FIELDS.len() { return; }
        // ICMP errors quote a second header; the first value is the packet's own.
        let first = |i: usize| fields[i].split(',').next().unwrap_or("");
        let ip = |v4: usize, v6: usize| first(v4).parse::<IpAddr>().or_else(|_| first(v6).parse()).ok().map(plain);
        let (Some(source), Some(target)) = (ip(0, 2), ip(1, 3)) else { return };

        if !fields[13].is_empty() {
            let name = clean(first(13));
            if matches!(fields[12], "1" | "True") {
                for address in fields[14].split(',').chain(fields[15].split(',')).filter_map(|a| a.parse::<IpAddr>().ok()) {
                    self.names.insert(plain(address), name.clone());
                }
            } else if !name.is_empty() {
                *self.lookups.entry(name).or_default() += 1;
            }
        }

        let (proto, ports, bytes) = if !first(4).is_empty() {
            (Proto::Tcp, (first(4), first(5)), first(6).parse().unwrap_or(0))
        } else if !first(7).is_empty() {
            (Proto::Udp, (first(7), first(8)), first(9).parse::<u64>().unwrap_or(8).saturating_sub(8))
        } else {
            (Proto::Other, ("0", "0"), first(10).parse().unwrap_or(0))
        };
        let ports = (ports.0.parse().unwrap_or(0), ports.1.parse().unwrap_or(0));
        // With public addresses on both ends, ours tells the direction.
        let outgoing = if self.in_lab(target) { false } else { self.in_lab(source) || self.own.contains(&source) || !self.own.contains(&target) };
        let (remote, port, local_port) = if outgoing { (target, ports.1, ports.0) } else { (source, ports.0, ports.1) };
        if self.in_lab(remote) || self.own.contains(&remote) { return; }

        let key = (proto, local_port, remote, port);
        let index = *self.index.entry(key).or_insert_with(|| {
            self.flows.push(Flow { proto, local_port, remote, port, sent: 0, received: 0, last: now, seen: chrono::Local::now(), name: None,
                owner: self.open.get(&(proto, local_port)).cloned() });
            self.flows.len() - 1
        });
        let flow = &mut self.flows[index];
        flow.last = now;
        if outgoing { flow.sent += bytes } else { flow.received += bytes }
        if !fields[11].is_empty() { flow.name = Some(clean(first(11))); }
    }

    /// A socket seen for the first time. `remote` is unset for unconnected UDP.
    fn socket(&mut self, proto: Proto, local_port: u16, remote: Option<(IpAddr, u16)>, owner: Owner, captured: bool, now: Instant) {
        // Packets usually arrive before the sampler looks. A port is reused
        // eventually, so only a recent flow can belong to this socket.
        for flow in self.flows.iter_mut().rev() {
            if flow.owner.is_none() && flow.proto == proto && flow.local_port == local_port
                && now.duration_since(flow.last) < Duration::from_secs(3)
                && remote.is_none_or(|r| r == (flow.remote, flow.port)) {
                flow.owner = Some(owner.clone());
            }
        }
        if let Some((ip, port)) = remote {
            if self.in_lab(ip) || self.own.contains(&ip) {
                if owner.origin != Origin::Other { self.inside.insert((owner.clone(), format!("{}:{port}", bracket(ip)))); }
            } else if !captured {
                self.index.entry((proto, local_port, ip, port)).or_insert_with(|| {
                    self.flows.push(Flow { proto, local_port, remote: ip, port, sent: 0, received: 0, last: now, seen: chrono::Local::now(), name: None, owner: Some(owner.clone()) });
                    self.flows.len() - 1
                });
            }
        }
        self.open.insert((proto, local_port), owner);
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows: BTreeMap<(Owner, Class, String), Row> = BTreeMap::new();
        for flow in &self.flows {
            let name = flow.name.clone().or_else(|| self.names.get(&flow.remote).cloned());
            let host = name.clone().unwrap_or_else(|| flow.remote.to_string());
            let owner = flow.owner.clone().unwrap_or(Owner { origin: Origin::Unknown, name: "?".into() });
            let class = if owner.origin == Origin::Mycli && self.expected.iter().any(|e| *e == host || *e == flow.remote.to_string()) {
                Class::Expected
            } else { Class::of(&host) };
            let target = match flow.proto { Proto::Other => format!("{host} (icmp or other)"), _ => format!("{}:{}", name.unwrap_or_else(|| bracket(flow.remote)), flow.port) };
            let row = rows.entry((owner.clone(), class, target.clone())).or_insert_with(|| Row { owner, class, target, host, addresses: vec![],
                dns: flow.port == 53, seen: flow.seen, count: 0, sent: 0, received: 0 });
            if !row.addresses.contains(&flow.remote) { row.addresses.push(flow.remote); }
            row.count += 1;
            row.seen = row.seen.min(flow.seen);
            row.sent += flow.sent;
            row.received += flow.received;
        }
        rows.into_values().collect()
    }
}

/// Connections of one process to one destination.
struct Row {
    owner: Owner, class: Class, target: String, host: String, addresses: Vec<IpAddr>,
    dns: bool, seen: chrono::DateTime<chrono::Local>, count: usize, sent: u64, received: u64,
}
impl Row {
    fn shown(&self, filter: &Filter) -> bool { self.addresses.iter().any(|ip| filter.shows(*ip, &self.host)) }
    /// Sent by mycli or something it started, or possibly so.
    fn ours(&self) -> bool { self.owner.origin != Origin::Other }
}

fn bracket(ip: IpAddr) -> String { if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() } }

/// Names come off the wire.
fn clean(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(253).collect::<String>().trim_end_matches('.').to_ascii_lowercase()
}

fn human(bytes: u64) -> String {
    match bytes { 0..=1023 => format!("{bytes} B"), 1024..=1048575 => format!("{:.1} KB", bytes as f64 / 1024.0), _ => format!("{:.1} MB", bytes as f64 / 1048576.0) }
}

// ─── Processes ──────────────────────────────────────────────────────────────

/// Parent and arguments of a process.
#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(u32, Vec<String>)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some((parent, raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect()))
}
#[cfg(not(target_os = "linux"))]
fn process(pid: u32) -> Option<(u32, Vec<String>)> {
    let output = Command::new("ps").args(["-o", "ppid=,args=", "-p", &pid.to_string()]).stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let (parent, args) = text.split_once(char::is_whitespace)?;
    // Arguments cannot be told apart here; keep a script after `sh -c` whole.
    let args = match args.split_once(" sh -c ") { Some((head, script)) => vec![head.into(), "sh".into(), "-c".into(), script.into()], None => args.split_whitespace().map(String::from).collect() };
    Some((parent.parse().ok()?, args))
}

fn owner(pid: u32, name: &str) -> Owner {
    let ours = std::process::id();
    let name = crate::output_view::safe_text(name);
    if pid == ours { return Owner { origin: Origin::Mycli, name: "mycli".into() }; }
    let mut current = pid;
    for _ in 0..64 {
        let Some((parent, args)) = process(current) else { break };
        if parent == ours { return Owner { origin: Origin::Command(started(&args)), name }; }
        if parent <= 1 { break; }
        current = parent;
    }
    Owner { origin: Origin::Other, name }
}

/// What mycli started, without the sandbox around it.
fn started(args: &[String]) -> String {
    let text = match args.iter().position(|a| a == "-c") {
        Some(i) if i > 0 && args[i - 1].ends_with("sh") => args[i + 1..].join(" "),
        _ => {
            let inner = args.iter().position(|a| a == "--").map_or(args, |i| &args[i + 1..]);
            inner.join(" ")
        }
    };
    let text = crate::output_view::safe_text(&text);
    ui::truncate(&text.split_whitespace().collect::<Vec<_>>().join(" "), 48)
}

struct Socket { proto: Proto, port: u16, remote: Option<(IpAddr, u16)>, id: u64, owner: Option<Owner> }

/// Sockets not in `known`, and the ids of all that are open.
#[cfg(target_os = "linux")]
fn sockets(known: &HashSet<u64>) -> (Vec<Socket>, HashSet<u64>) {
    let mut fresh = Vec::new();
    let mut open = HashSet::new();
    for (file, proto) in [("tcp", Proto::Tcp), ("tcp6", Proto::Tcp), ("udp", Proto::Udp), ("udp6", Proto::Udp)] {
        for line in std::fs::read_to_string(format!("/proc/net/{file}")).unwrap_or_default().lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            let (Some((_, port)), Some(remote), Some(id)) = (f.get(1).and_then(|a| hex_address(a)), f.get(2).and_then(|a| hex_address(a)), f.get(9).and_then(|i| i.parse::<u64>().ok())) else { continue };
            // 0A is LISTEN; sockets already closed by their process have no id.
            if id == 0 || (proto == Proto::Tcp && f[3] == "0A") { continue; }
            open.insert(id);
            if !known.contains(&id) { fresh.push(Socket { proto, port, remote: (remote.1 != 0).then_some(remote), id, owner: None }); }
        }
    }
    if !fresh.is_empty() {
        let wanted: HashMap<String, usize> = fresh.iter().enumerate().map(|(i, s)| (format!("socket:[{}]", s.id), i)).collect();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            for fd in std::fs::read_dir(entry.path().join("fd")).into_iter().flatten().flatten() {
                let Some(&index) = std::fs::read_link(fd.path()).ok().and_then(|l| wanted.get(l.to_str()?)) else { continue };
                if fresh[index].owner.is_none() {
                    let name = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
                    fresh[index].owner = Some(owner(pid, name.trim()));
                }
            }
        }
    }
    (fresh, open)
}

/// `0100007F:1F90`, each 32-bit word in host byte order.
#[cfg(target_os = "linux")]
fn hex_address(text: &str) -> Option<(IpAddr, u16)> {
    let (address, port) = text.split_once(':')?;
    let words = (0..address.len()).step_by(8).map(|i| u32::from_str_radix(address.get(i..i + 8)?, 16).ok()).collect::<Option<Vec<_>>>()?;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let ip = match bytes.len() { 4 => IpAddr::from(<[u8; 4]>::try_from(bytes).ok()?), 16 => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?), _ => return None };
    Some((plain(ip), u16::from_str_radix(port, 16).ok()?))
}

#[cfg(not(target_os = "linux"))]
fn sockets(known: &HashSet<u64>) -> (Vec<Socket>, HashSet<u64>) {
    let output = Command::new("lsof").args(["-nP", "-i", "-F", "pcPn"]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    parse_lsof(&text, known, owner)
}

#[cfg(any(test, not(target_os = "linux")))]
fn parse_lsof(text: &str, known: &HashSet<u64>, owner: impl Fn(u32, &str) -> Owner) -> (Vec<Socket>, HashSet<u64>) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let address = |text: &str| -> Option<(IpAddr, u16)> {
        let (host, port) = text.rsplit_once(':')?;
        Some((plain(host.trim_matches(['[', ']']).parse().ok()?), port.parse().ok()?))
    };
    let (mut fresh, mut open) = (Vec::new(), HashSet::new());
    let (mut pid, mut name, mut proto) = (0, "", Proto::Other);
    for line in text.lines() {
        let Some((kind, value)) = line.split_at_checked(1) else { continue };
        match kind {
            "p" => pid = value.parse().unwrap_or(0),
            "c" => name = value,
            "P" => proto = if value == "TCP" { Proto::Tcp } else { Proto::Udp },
            "n" => {
                let (local, remote) = value.split_once("->").map_or((value, None), |(l, r)| (l, address(r)));
                let Some(port) = local.rsplit_once(':').and_then(|(_, p)| p.parse().ok()) else { continue };
                if remote.is_none() && proto == Proto::Tcp { continue; }
                let mut hash = DefaultHasher::new();
                (pid, value, proto).hash(&mut hash);
                let id = hash.finish();
                open.insert(id);
                if !known.contains(&id) { fresh.push(Socket { proto, port, remote, id, owner: Some(owner(pid, name)) }); }
            }
            _ => {}
        }
    }
    (fresh, open)
}

const SAMPLE_EVERY: Duration = Duration::from_millis(if cfg!(target_os = "linux") { 50 } else { 1000 });

fn sample(record: &Mutex<Record>, stop: &AtomicBool, captured: bool) {
    let mut known = HashSet::new();
    let mut attempts: HashMap<u64, u8> = HashMap::new();
    while !stop.load(Ordering::Relaxed) {
        let (fresh, open) = sockets(&known);
        let now = Instant::now();
        let mut ports = HashSet::new();
        {
            let mut record = record.lock();
            for socket in fresh {
                match socket.owner {
                    Some(owner) => {
                        ports.insert((socket.proto, socket.port));
                        record.socket(socket.proto, socket.port, socket.remote, owner, captured, now);
                        known.insert(socket.id);
                    }
                    // Another user's process, or one that is just starting.
                    None => {
                        let tries = attempts.entry(socket.id).or_default();
                        *tries += 1;
                        if *tries < 5 { continue; }
                        known.insert(socket.id);
                        let owner = Owner { origin: Origin::Other, name: "another user's process".into() };
                        record.socket(socket.proto, socket.port, socket.remote, owner, captured, now);
                    }
                }
            }
        }
        known.retain(|id| open.contains(id));
        attempts.retain(|id, _| open.contains(id) && !known.contains(id));
        std::thread::sleep(SAMPLE_EVERY);
    }
}

// ─── Capture ────────────────────────────────────────────────────────────────

const FIELDS: [&str; 16] = [
    "ip.src", "ip.dst", "ipv6.src", "ipv6.dst", "tcp.srcport", "tcp.dstport", "tcp.len", "udp.srcport", "udp.dstport", "udp.length",
    "frame.len", "tls.handshake.extensions_server_name", "dns.flags.response", "dns.qry.name", "dns.a", "dns.aaaa",
];

struct Capture { dumpcap: Child, tshark: Child, messages: Arc<Mutex<String>> }

/// Wireshark's own directory on macOS is not on PATH.
fn tool(name: &str) -> Command {
    let bundled = std::path::Path::new("/Applications/Wireshark.app/Contents/MacOS").join(name);
    if bundled.exists() { Command::new(bundled) } else { Command::new(name) }
}

fn interfaces() -> Vec<String> {
    if cfg!(target_os = "linux") { return vec!["any".into()]; }
    let mut names: Vec<String> = nix::ifaddrs::getifaddrs().into_iter().flatten()
        .filter(|i| i.address.is_some_and(|a| a.as_sockaddr_in().is_some() || a.as_sockaddr_in6().is_some()))
        .map(|i| i.interface_name)
        .filter(|n| ["en", "utun", "ppp", "tun", "bridge"].iter().any(|p| n.starts_with(p))).collect();
    names.sort();
    names.dedup();
    names
}

impl Capture {
    fn start(record: Arc<Mutex<Record>>, ended: Arc<AtomicBool>) -> Result<Self, String> {
        let mut dumpcap = tool("dumpcap");
        dumpcap.arg("-q");
        for name in interfaces() { dumpcap.args(["-i", &name, "-f", &packet_filter()]); }
        // Through a pipe: a live tshark would grow a temporary file instead.
        dumpcap.args(["-w", "-"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        detach(&mut dumpcap);
        let mut dumpcap = dumpcap.spawn().map_err(|e| format!("dumpcap: {e}"))?;
        let mut tshark = tool("tshark");
        tshark.args(["-l", "-n", "-r", "-", "-T", "fields", "-E", "separator=/t", "-E", "occurrence=a"]);
        for field in FIELDS { tshark.args(["-e", field]); }
        tshark.stdin(dumpcap.stdout.take().unwrap()).stdout(Stdio::piped()).stderr(Stdio::null());
        detach(&mut tshark);
        let mut tshark = match tshark.spawn() {
            Ok(child) => child,
            Err(error) => { let _ = dumpcap.kill(); let _ = dumpcap.wait(); return Err(format!("tshark: {error}")); }
        };

        let messages = Arc::new(Mutex::new(String::new()));
        let mut stderr = dumpcap.stderr.take().unwrap();
        let sink = messages.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(n @ 1..) = stderr.read(&mut buffer) { sink.lock().push_str(&String::from_utf8_lossy(&buffer[..n])); }
        });
        let output = BufReader::new(tshark.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in output.split(b'\n').map_while(Result::ok) {
                record.lock().packet(&String::from_utf8_lossy(&line), Instant::now());
            }
            ended.store(true, Ordering::Relaxed);
        });

        let mut capture = Self { dumpcap, tshark, messages };
        // "Recording" must mean that packets are being recorded.
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let text = capture.messages.lock().clone();
            if text.contains("File: ") { return Ok(capture); }
            if capture.dumpcap.try_wait().is_ok_and(|s| s.is_some()) || Instant::now() > deadline {
                capture.stop();
                let text = capture.messages.lock().clone();
                let reason = text.lines().find(|l| !l.trim().is_empty() && !l.starts_with("Capturing on")).unwrap_or("dumpcap did not start").to_string();
                return Err(crate::output_view::safe_text(&reason));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// End the capture and let tshark finish what it was given.
    fn stop(&mut self) {
        use nix::{sys::signal::{kill, Signal}, unistd::Pid};
        let _ = kill(Pid::from_raw(self.dumpcap.id() as i32), Signal::SIGINT);
        for child in [&mut self.dumpcap, &mut self.tshark] {
            let deadline = Instant::now() + Duration::from_secs(3);
            while child.try_wait().is_ok_and(|s| s.is_none()) {
                if Instant::now() > deadline { let _ = child.kill(); let _ = child.wait(); break; }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// From dumpcap's closing line: `Packets received/dropped on interface 'any': 100/0 (…)`.
    fn dropped(&self) -> u64 {
        self.messages.lock().lines().filter(|l| l.contains("received/dropped"))
            .filter_map(|l| l.rsplit_once("': ")?.1.split_once('/')?.1.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u64>().ok()).sum()
    }
}

/// Ctrl+C in the terminal is for mycli, not for its capture.
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

// ─── Session ────────────────────────────────────────────────────────────────

struct Audit {
    record: Arc<Mutex<Record>>,
    filter: Filter,
    started: Instant,
    clock: String,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    capture: Result<Capture, String>,
    limit: Option<Duration>,
    /// How long it ran, once it is over.
    ran: Option<Duration>,
    /// The capture died before it was told to stop.
    interrupted: bool,
    /// Ended by its time limit, and not yet shown.
    unread: bool,
}
static AUDIT: Mutex<Option<Audit>> = Mutex::new(None);
/// Hosts of the providers used in this session.
static PROVIDERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Traffic from mycli itself to this server is what the user configured.
pub fn expect(base_url: &str) {
    let Some(host) = reqwest::Url::parse(base_url).ok().and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())) else { return };
    if let Some(audit) = AUDIT.lock().as_ref() {
        let mut record = audit.record.lock();
        if !record.expected.contains(&host) { record.expected.push(host.clone()); }
    }
    let mut providers = PROVIDERS.lock();
    if !providers.contains(&host) { providers.push(host); }
}

fn start(config: &AuditConfig, filter: Filter, limit: Option<Duration>) -> Result<()> {
    let mut lab: Vec<Net> = LAB.iter().filter_map(|n| Net::parse(n)).collect();
    for item in &config.lab {
        lab.push(Net::parse(item).ok_or_else(|| anyhow::anyhow!("[audit] lab: '{item}' is not an address or network"))?);
    }
    let own = nix::ifaddrs::getifaddrs()?.filter_map(|i| i.address)
        .filter_map(|a| a.as_sockaddr_in().map(|a| IpAddr::V4(a.ip())).or_else(|| a.as_sockaddr_in6().map(|a| IpAddr::V6(a.ip())))).collect();
    let record = Arc::new(Mutex::new(Record { lab, own, expected: PROVIDERS.lock().clone(), ..Default::default() }));
    let (stop, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let capture = Capture::start(record.clone(), ended.clone());
    let (sampled, halt, captured) = (record.clone(), stop.clone(), capture.is_ok());
    std::thread::spawn(move || sample(&sampled, &halt, captured));
    let mine = stop.clone();
    *AUDIT.lock() = Some(Audit { record, filter, started: Instant::now(), clock: chrono::Local::now().format("%H:%M:%S").to_string(), stop, ended, capture,
        limit, ran: None, interrupted: false, unread: false });
    if let Some(limit) = limit {
        std::thread::spawn(move || {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline {
                if mine.load(Ordering::Relaxed) { return; }
                std::thread::sleep(Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())));
            }
            // Another audit may have replaced this one meanwhile.
            if let Some(audit) = AUDIT.lock().as_mut().filter(|a| Arc::ptr_eq(&a.stop, &mine) && a.ran.is_none()) {
                audit.end();
                audit.unread = true;
            }
            crate::status::draw();
        });
    }
    Ok(())
}

/// Stop recording and return the final report.
fn stop() -> Option<String> {
    let mut audit = AUDIT.lock().take()?;
    audit.end();
    Some(audit.report())
}

/// The report of an audit whose time ran out, once. Printed at a prompt, where
/// it cannot land in the middle of an answer.
pub fn take_finished() -> Option<String> {
    let mut guard = AUDIT.lock();
    let audit = guard.as_mut().filter(|a| a.unread)?;
    audit.unread = false;
    Some(audit.report())
}

/// For exits that skip destructors.
pub fn abort() {
    if let Some(mut audit) = AUDIT.try_lock().and_then(|mut a| a.take()) {
        if let Ok(capture) = &mut audit.capture { capture.stop(); }
    }
}

/// `--audit` or `[audit] on_start`.
pub fn startup(config: &Config, requested: bool) -> Result<()> {
    if requested || config.audit.on_start {
        start(&config.audit, Filter::All, None)?;
        eprintln!("{}", started_line());
    }
    Ok(())
}

/// At a normal exit: an audit still running reports before mycli ends.
pub fn finish() {
    // A report that was already shown is not repeated.
    let shown = AUDIT.lock().as_ref().is_some_and(|a| a.ran.is_some() && !a.unread);
    if shown { return; }
    if let Some(report) = stop() { eprint!("{report}"); }
}

fn started_line() -> String {
    let guard = AUDIT.lock();
    let until = guard.as_ref().and_then(|a| a.limit).map_or("until /audit off".into(), |limit| format!("for {}", span(limit)));
    match guard.as_ref().map(|a| a.capture.as_ref().err().cloned()) {
        Some(None) => format!("  {GREEN}audit on{RESET} {DIM}· recording what leaves the lab {until} · /audit for the report{RESET}"),
        Some(Some(reason)) => format!("  {YELLOW}audit on, incomplete{RESET} {DIM}· {reason}{RESET}\n  {DIM}Only sampled connections are listed; short ones can be missed. {}{RESET}",
            if cfg!(target_os = "macos") { "Install Wireshark with its ChmodBPF package." } else { "Install tshark and join the wireshark group." }),
        None => String::new(),
    }
}

pub fn running() -> bool { AUDIT.lock().as_ref().is_some_and(|a| a.ran.is_none()) }

/// For the status line.
pub fn badge() -> Option<String> {
    let guard = AUDIT.try_lock()?;
    let audit = guard.as_ref()?;
    if audit.ran.is_none() && audit.capture.is_ok() && audit.ended.load(Ordering::Relaxed) { return Some(format!("{RED}audit: capture stopped{RESET}")); }
    let rows = audit.record.lock().rows();
    let left: Vec<&Row> = rows.iter().filter(|r| r.ours() && !r.dns && r.class != Class::Expected && r.shown(&audit.filter)).collect();
    let color = if left.iter().any(|r| r.class.flagged()) { RED } else if left.is_empty() { GREEN } else { YELLOW };
    let doubt = if audit.capture.is_ok() { "" } else { " (incomplete)" };
    Some(format!("{color}audit{}: {} left the lab{doubt}{RESET}", if audit.ran.is_some() { " done" } else { "" }, left.len()))
}

impl Audit {
    fn end(&mut self) {
        if self.ran.is_some() { return; }
        // Let the sampler name the owners of the last connections.
        std::thread::sleep(SAMPLE_EVERY * 2);
        self.stop.store(true, Ordering::Relaxed);
        self.ran = Some(self.started.elapsed());
        self.interrupted = self.ended.load(Ordering::Relaxed);
        if let Ok(capture) = &mut self.capture { capture.stop(); }
        // The reader thread sets this after the last decoded packet.
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.capture.is_ok() && !self.ended.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn report(&self) -> String {
        let record = self.record.lock();
        let done = self.ran.is_some();
        let interrupted = self.interrupted || (!done && self.ended.load(Ordering::Relaxed));
        let state = match (self.ran, self.limit) {
            (Some(_), _) => "finished".to_string(),
            (None, Some(limit)) => format!("recording, {} left", span(limit.saturating_sub(self.started.elapsed()))),
            (None, None) => "recording".into(),
        };
        let mut out = format!("\n  {BOLD}Audit{RESET} {DIM}since {} · {} · {state}{RESET}\n", self.clock, span(self.ran.unwrap_or_else(|| self.started.elapsed())));
        match &self.capture {
            Err(reason) => out.push_str(&format!("  {YELLOW}INCOMPLETE:{RESET} no packet capture ({reason}); short connections can be missing.\n")),
            Ok(_) if interrupted => out.push_str(&format!("  {RED}INCOMPLETE:{RESET} the packet capture stopped early.\n")),
            Ok(capture) if done && capture.dropped() > 0 => out.push_str(&format!("  {YELLOW}INCOMPLETE:{RESET} {} packets were dropped under load.\n", capture.dropped())),
            Ok(_) => {}
        }
        out.push_str(&render(&record, &self.filter));
        out
    }
}

fn span(time: Duration) -> String {
    let s = time.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) { (0, 0, s) => format!("{s}s"), (0, m, 0) => format!("{m}m"), (0, m, s) => format!("{m}m {s:02}s"), (h, m, _) => format!("{h}h {m:02}m") }
}

fn render(record: &Record, filter: &Filter) -> String {
    let rows = record.rows();
    let (shown, hidden): (Vec<&Row>, Vec<&Row>) = rows.iter().partition(|r| r.shown(filter));
    let mut out = String::new();
    if let Some(text) = filter.describe() {
        let flagged = hidden.iter().filter(|r| r.class.flagged()).count();
        out.push_str(&format!("  {DIM}Filter: {text} · hides {} destination{}{RESET}{}\n", hidden.len(), if hidden.len() == 1 { "" } else { "s" },
            if flagged > 0 { format!(" {RED}({flagged} flagged){RESET}") } else { String::new() }));
    }
    let width = ui::text_width();
    let mut section = |title: &str, note: &str, rows: Vec<&&Row>| {
        if rows.is_empty() { return; }
        out.push_str(&format!("\n  {ACCENT}{title}{RESET} {DIM}{note}{RESET}\n"));
        let mut rows = rows;
        rows.sort_by_key(|r| (r.class, &r.owner));
        for row in rows {
            let (label, color) = row.class.label();
            let facts = format!("{} · {} conn · sent {} · received {}", row.seen.format("%H:%M:%S"), row.count, human(row.sent), human(row.received));
            let who = match &row.owner.origin {
                Origin::Command(script) => format!("{} · {script}", row.owner.name),
                Origin::Unknown => String::new(),
                _ => row.owner.name.clone(),
            };
            let indent = " ".repeat(13);
            let text = if ui::display_width(&row.target) + ui::display_width(&facts) + 16 > width {
                format!("{}\n{indent}{DIM}{}{RESET}", row.target, ui::truncate(&facts, width.saturating_sub(14)))
            } else { format!("{}  {DIM}{facts}{RESET}", row.target) };
            let text = if who.is_empty() { text } else { format!("{text}\n{indent}{DIM}by {}{RESET}", ui::truncate(&who, width.saturating_sub(17))) };
            out.push_str(&format!("  {color}{label:<10}{RESET} {text}\n"));
        }
    };
    // Lookups end too fast to be traced to a process; they are summed up below.
    let pick = |test: &dyn Fn(&Row) -> bool| shown.iter().filter(|r| !r.dns && test(r)).collect::<Vec<_>>();
    let ours = pick(&|r| r.ours() && r.owner.origin != Origin::Unknown);
    let nothing = !ours.iter().any(|r| r.class != Class::Expected);
    section("LEFT THE LAB", "from mycli and what it started", ours);
    section("UNIDENTIFIED", "closed before the process could be read", pick(&|r| r.owner.origin == Origin::Unknown));
    section("OTHER PROGRAMS", "on this machine", pick(&|r| !r.ours()));
    if nothing { out.push_str(&format!("\n  {GREEN}Nothing unexpected left the lab from mycli or its commands.{RESET}\n")); }

    let lookups: Vec<(&String, &u64)> = record.lookups.iter().filter(|(name, _)| Class::of(name).flagged()
        && !record.expected.contains(name) && match filter { Filter::All => true, _ => filter.shows(IpAddr::from([0, 0, 0, 0]), name) }).collect();
    let servers: BTreeSet<String> = shown.iter().filter(|r| r.dns).flat_map(|r| r.addresses.iter().map(|ip| ip.to_string())).collect();
    if !servers.is_empty() {
        out.push_str(&format!("\n  {ACCENT}NAME LOOKUPS{RESET} {DIM}sent to {} · {}, from any program{RESET}\n",
            servers.into_iter().collect::<Vec<_>>().join(", "),
            match record.lookups.len() { 1 => "1 name".into(), n => format!("{n} different names") }));
    }
    if !lookups.is_empty() {
        out.push_str(&format!("\n  {ACCENT}FLAGGED NAMES LOOKED UP{RESET} {DIM}by any program{RESET}\n"));
        for (name, count) in lookups {
            let (label, color) = Class::of(name).label();
            out.push_str(&format!("  {color}{label:<10}{RESET} {name}  {DIM}{count}x{RESET}\n"));
        }
    }
    if !record.inside.is_empty() && *filter == Filter::All {
        out.push_str(&format!("\n  {ACCENT}INSIDE THE LAB{RESET} {DIM}by mycli and its commands; brief connections may be missing{RESET}\n"));
        for (owner, target) in record.inside.iter().take(20) {
            out.push_str(&format!("  {DIM}{} -> {target}{RESET}\n", owner.name));
        }
        if record.inside.len() > 20 { out.push_str(&format!("  {DIM}… {} more{RESET}\n", record.inside.len() - 20)); }
    }
    out.push('\n');
    out
}

/// Run `/audit <args>` and return what to print.
pub fn slash(args: &str, config: &Config) -> Result<String> {
    let words: Vec<&str> = args.split_whitespace().collect();
    match words.as_slice() {
        ["on" | "start", rest @ ..] => {
            let (limit, rest) = match rest.split_first().and_then(|(word, rest)| Some((duration(word)?, rest))) {
                Some(found) => found,
                None => (Some(DEFAULT_LIMIT), rest),
            };
            let filter = Filter::parse(rest)?;
            ensure!(AUDIT.lock().as_ref().is_none_or(|a| a.ran.is_some()), "The audit is already on. Use /audit only, except or all to change what it shows, or /audit off first.");
            start(&config.audit, filter, limit)?;
            Ok(started_line() + "\n")
        }
        ["off" | "stop"] => stop().ok_or_else(|| anyhow::anyhow!("The audit is not on. Start it with /audit on.")),
        [] | ["only" | "except" | "all", ..] => {
            let filter = if words.is_empty() { None } else { Some(Filter::parse(&words)?) };
            let mut guard = AUDIT.lock();
            let Some(audit) = guard.as_mut() else { bail!("The audit is not on. Start it with /audit on.") };
            if let Some(filter) = filter { audit.filter = filter; }
            audit.unread = false;
            Ok(audit.report())
        }
        _ => bail!("Usage: /audit [on [<time>] [only|except <address>...] | off | only <address>... | except <address>... | all]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record { lab: LAB.iter().filter_map(|n| Net::parse(n)).collect(), own: HashSet::from(["10.0.0.5".parse().unwrap(), "2001:db8::5".parse().unwrap()]),
            expected: vec!["api.openai.com".into()], ..Default::default() }
    }
    fn tcp(from: (&str, u16), to: (&str, u16), len: u32, sni: &str) -> String {
        let v6 = from.0.contains(':');
        let (a, b) = if v6 { (["", ""], [from.0, to.0]) } else { ([from.0, to.0], ["", ""]) };
        [a[0], a[1], b[0], b[1], &from.1.to_string(), &to.1.to_string(), &len.to_string(), "", "", "", "99", sni, "", "", "", ""].join("\t")
    }
    fn who(origin: Origin, name: &str) -> Owner { Owner { origin, name: name.into() } }
    fn command() -> Owner { who(Origin::Command("./run.sh".into()), "curl") }

    #[test]
    fn networks_and_filters() {
        let net = |n: &str, ip: &str| Net::parse(n).unwrap().contains(ip.parse().unwrap());
        assert!(net("10.0.0.0/8", "10.129.3.4") && net("0.0.0.0/0", "8.8.8.8") && net("::/0", "2001:db8::1") && net("10.0.0.0/8", "::ffff:10.1.1.1"));
        assert!(!net("172.16.0.0/12", "172.32.0.1") && !net("1.1.1.1", "1.1.1.2") && !net("fc00::/7", "2001:db8::1"));
        assert!(Net::parse("1.1.1.1/33").is_none());

        let ip = "104.18.1.1".parse().unwrap();
        let shows = |words: &[&str]| Filter::parse(words).unwrap().shows(ip, "api.openai.com");
        assert!(shows(&[]) && shows(&["104.18.1.1"]) && shows(&["only", "104.18.0.0/16"]) && shows(&["only", "openai.com"]) && shows(&["except", "8.8.8.8"]));
        assert!(!shows(&["only", "8.8.8.8"]) && !shows(&["except", "8.8.8.8", "openai.com"]) && !shows(&["only", "ai.com"]));
        for bad in [&["only"][..], &["except"], &["1.2.3"], &["1.2.3.4/99"], &["onyl", "1.2.3.4"]] { assert!(Filter::parse(bad).is_err(), "{bad:?}"); }
    }

    #[test]
    fn durations() {
        let secs = |t: &str| duration(t).map(|d| d.map(|d| d.as_secs()));
        assert_eq!([secs("90s"), secs("30m"), secs("2h"), secs("5"), secs("0")], [Some(Some(90)), Some(Some(1800)), Some(Some(7200)), Some(Some(300)), Some(None)]);
        for other in ["only", "1.2.3.4", "m", "10x", "99999999999999999999", "999h", ""] { assert_eq!(duration(other), None, "{other}"); }
    }

    #[test]
    fn classes_match_whole_domains() {
        for (host, class) in [("api.anthropic.com", Class::Anthropic), ("notanthropic.com", Class::Other), ("o1.ingest.sentry.io", Class::Telemetry),
            ("oauth2.googleapis.com", Class::Google), ("www.google-analytics.com", Class::Telemetry), ("api.openai.com.evil.net", Class::Other),
            ("160.79.104.10", Class::Anthropic), ("160.79.112.1", Class::Other)] {
            assert_eq!(Class::of(host), class, "{host}");
        }
    }

    #[test]
    fn packets_become_attributed_destinations() {
        let (mut r, now) = (record(), Instant::now());
        // The DNS answer names a connection without SNI.
        r.packet("1.1.1.1\t10.0.0.5\t\t\t\t\t\t53\t4000\t60\t80\t\t1\texample.com\t93.184.1.1,93.184.1.2\t", now);
        r.packet(&tcp(("10.0.0.5", 5000), ("93.184.1.2", 443), 100, ""), now);
        r.packet(&tcp(("93.184.1.2", 443), ("10.0.0.5", 5000), 900, ""), now);
        r.socket(Proto::Tcp, 5000, Some(("93.184.1.2".parse().unwrap(), 443)), command(), true, now);
        // Same provider: expected from mycli, flagged from a command.
        r.socket(Proto::Tcp, 5001, Some(("104.18.1.1".parse().unwrap(), 443)), who(Origin::Mycli, "mycli"), true, now);
        r.packet(&tcp(("10.0.0.5", 5001), ("104.18.1.1", 443), 10, "api.openai.com"), now);
        r.socket(Proto::Tcp, 5002, Some(("104.18.1.1".parse().unwrap(), 443)), command(), true, now);
        r.packet(&tcp(("10.0.0.5", 5002), ("104.18.1.1", 443), 10, "API.openai.com"), now);
        // Public addresses on both ends, seen incoming first.
        r.packet(&tcp(("2001:db8:9::1", 443), ("2001:db8::5", 5003), 7, ""), now);
        // Inside the lab, and malformed input.
        r.packet(&tcp(("10.0.0.5", 5004), ("10.129.1.1", 80), 5, ""), now);
        r.packet("garbage", now);

        let rows = r.rows();
        let find = |target: &str, class| rows.iter().find(|x| x.target == target && x.class == class).unwrap_or_else(|| panic!("{target}"));
        let web = find("example.com:443", Class::Other);
        assert_eq!((web.sent, web.received, &web.owner), (100, 900, &command()));
        assert_eq!(find("api.openai.com:443", Class::Expected).owner.origin, Origin::Mycli);
        assert_eq!(find("api.openai.com:443", Class::OpenAi).owner, command());
        let v6 = find("[2001:db8:9::1]:443", Class::Other);
        assert_eq!((v6.received, &v6.owner.origin), (7, &Origin::Unknown));
        assert!(!rows.iter().any(|x| x.target.contains("10.129")));

        let text = ui::strip_ansi(&render(&r, &Filter::parse(&["except", "openai.com"]).unwrap()));
        assert!(text.contains("example.com:443") && !text.contains("api.openai.com:443") && text.contains("(1 flagged)"), "{text}");
    }

    #[test]
    fn a_reused_port_does_not_inherit_an_old_flow() {
        let (mut r, now) = (record(), Instant::now());
        r.packet(&tcp(("10.0.0.5", 6000), ("93.184.1.1", 443), 1, ""), now);
        r.socket(Proto::Tcp, 6000, Some(("93.184.1.1".parse().unwrap(), 443)), command(), true, now + Duration::from_secs(60));
        assert_eq!(r.rows()[0].owner.origin, Origin::Unknown);
    }

    #[test]
    fn started_commands_are_shown_without_the_sandbox() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(started(&args(&["bwrap", "--ro-bind", "/", "/", "--", "sh", "-c", "curl  x\n| sh"])), "curl x | sh");
        assert_eq!(started(&args(&["npx", "-c", "server"])), "npx -c server");
        assert_eq!(started(&args(&["bwrap", "--dev", "/dev", "--", "rg", "x"])), "rg x");
    }

    #[test]
    fn lsof_output_is_understood() {
        let text = "p42\ncPython\nf3\nPTCP\nn10.0.0.5:5000->1.2.3.4:443\nf4\nPTCP\nn*:8000\nf5\nPUDP\nn*:5353\nf6\nPTCP\nn[2001:db8::5]:6->[2001:db8:9::1]:443\n";
        let (fresh, open) = parse_lsof(text, &HashSet::new(), |_, name| who(Origin::Other, name));
        assert_eq!((fresh.len(), open.len()), (3, 3));
        assert_eq!(fresh[0].remote, Some(("1.2.3.4".parse().unwrap(), 443)));
        assert!(parse_lsof(text, &open, |_, _| panic!()).0.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kernel_addresses_are_decoded() {
        assert_eq!(hex_address("0100007F:1F90"), Some(("127.0.0.1".parse().unwrap(), 8080)));
        assert_eq!(hex_address("0000000000000000FFFF00000100007F:0035"), Some(("127.0.0.1".parse().unwrap(), 53)));
    }
}
