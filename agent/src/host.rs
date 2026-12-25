use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{fs, io, path::Path, process::Command, time::Instant};

const GIB: f64 = (1 << 30) as f64;

fn virtualization() -> Option<String> {
    let out = Command::new("timeout")
        .args(["1", "systemd-detect-virt"])
        .output()
        .ok()?;
    let kind = std::str::from_utf8(&out.stdout).ok()?.trim();
    (out.status.success()
        && kind != "none"
        && (1..=32).contains(&kind.len())
        && kind
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c)))
    .then(|| kind.to_owned())
}

// /proc/net/sockstat gives totals without enumerating the machine's sockets.
fn in_use(text: &str, family: &str) -> Option<u64> {
    let mut fields = text
        .lines()
        .find_map(|s| s.strip_prefix(family))?
        .split_whitespace();
    if fields.next()? != "inuse" {
        return None;
    }
    fields.next()?.parse().ok()
}

fn activity(proc: &Path) -> (Option<usize>, Option<u64>, Option<u64>) {
    let procs = fs::read_dir(proc).ok().map(|entries| {
        entries
            .flatten()
            .filter(|e| {
                e.file_name()
                    .as_encoded_bytes()
                    .iter()
                    .all(u8::is_ascii_digit)
            })
            .count()
    });
    let Ok(v4) = fs::read_to_string(proc.join("net/sockstat")) else {
        return (procs, None, None);
    };
    let tcp = in_use(&v4, "TCP:");
    let udp = in_use(&v4, "UDP:");
    match fs::read_to_string(proc.join("net/sockstat6")) {
        Ok(v6) => (
            procs,
            tcp.zip(in_use(&v6, "TCP6:")).map(|(a, b)| a + b),
            udp.zip(in_use(&v6, "UDP6:")).map(|(a, b)| a + b),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (procs, tcp, udp),
        Err(_) => (procs, None, None),
    }
}

fn default_nic() -> Result<String> {
    for line in fs::read_to_string("/proc/net/route")?.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        if parts.next() == Some("00000000") {
            return Ok(name.into());
        }
    }
    for entry in fs::read_dir("/sys/class/net")? {
        let name = entry?.file_name();
        if name != "lo" {
            return Ok(name.to_string_lossy().into_owned());
        }
    }
    Ok("lo".into())
}

struct Counters {
    at: Instant,
    total: u64,
    idle: u64,
    tx: u64,
    rx: u64,
}

impl Counters {
    fn read(nic: &str) -> Result<Self> {
        let cpu = fs::read_to_string("/proc/stat")?;
        let fields = cpu
            .lines()
            .next()
            .context("missing CPU counters")?
            .split_whitespace()
            .skip(1)
            .take(8)
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(fields.len() >= 5, "missing idle counter");
        let device = Path::new("/sys/class/net").join(nic).join("statistics");
        let counter = |name: &str| -> Result<u64> {
            let raw = fs::read_to_string(device.join(name))
                .with_context(|| format!("无法读取网卡 {nic} 的 {name}"))?;
            Ok(raw.trim().parse()?)
        };
        Ok(Self {
            at: Instant::now(),
            total: fields.iter().sum(),
            idle: fields[3] + fields[4],
            tx: counter("tx_bytes")?,
            rx: counter("rx_bytes")?,
        })
    }
}

fn rate(bytes: u64, prior: u64, seconds: f64) -> Option<f64> {
    (seconds >= 0.1 && bytes >= prior).then(|| {
        let mbps = (bytes - prior) as f64 * 8.0 / seconds / 1_000_000.0;
        (mbps * 100_000.0).round() / 100_000.0
    })
}

fn disk() -> io::Result<(f64, f64)> {
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: "/" is NUL-terminated and statvfs initializes the struct on success.
    let stat = unsafe {
        if libc::statvfs(c"/".as_ptr(), stat.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        stat.assume_init()
    };
    Ok((
        stat.f_blocks as f64 * stat.f_frsize as f64,
        (stat.f_blocks - stat.f_bfree) as f64 * stat.f_frsize as f64,
    ))
}

pub struct LinuxHost {
    fixed: Value,
    nic: String,
    prior: Counters,
}

impl LinuxHost {
    pub fn new(nic: Option<String>) -> Result<Self> {
        let nic = match nic.filter(|s| !s.is_empty()) {
            Some(nic) => nic,
            None => default_nic()?,
        };
        let prior = Counters::read(&nic)?;
        let os = fs::read_to_string("/etc/os-release")
            .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
            .unwrap_or_default();
        let pretty = os
            .lines()
            .find_map(|l| l.strip_prefix("PRETTY_NAME="))
            .unwrap_or("Linux")
            .trim_matches(['"', '\'']);
        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").ok();
        let stat = fs::read_to_string("/proc/stat")?;
        let boot = stat
            .lines()
            .find_map(|l| l.strip_prefix("btime "))
            .context("missing boot time")?
            .parse::<u64>()?;
        let cpu = fs::read_to_string("/proc/cpuinfo")?;
        let arch = std::env::consts::ARCH;
        let processor = cpu
            .lines()
            .find(|s| s.starts_with("model name"))
            .and_then(|s| s.split_once(':'))
            .map_or(arch, |(_, s)| s.trim());
        let cores = stat
            .lines()
            .filter(|l| {
                l.strip_prefix("cpu")
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            })
            .count();
        let fixed = json!({
            "os": pretty, "kernel": kernel.as_deref().map(str::trim), "arch": arch, "virt": virtualization(),
            "processor": processor, "cores": cores, "nic": nic, "boot": boot * 1000, "version": "linkscope/2",
        });
        Ok(Self { fixed, nic, prior })
    }

    pub fn read(&mut self) -> Result<Value> {
        let current = Counters::read(&self.nic)?;
        let last = &self.prior;
        let elapsed = current.at.duration_since(last.at).as_secs_f64();
        let cpu = (current.total > last.total).then(|| {
            let ratio =
                current.idle.saturating_sub(last.idle) as f64 / (current.total - last.total) as f64;
            ((1.0 - ratio).clamp(0.0, 1.0) * 10_000.0).round() / 100.0
        });
        let mem = fs::read_to_string("/proc/meminfo")?;
        let bytes = |key: &str| -> Result<f64> {
            Ok(mem
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|s| s.split_whitespace().next())
                .context("missing memory counter")?
                .parse::<f64>()?
                * 1024.0)
        };
        let total = bytes("MemTotal:")?;
        let used = total - bytes("MemAvailable:")?;
        let (disk_total, disk_used) = disk()?;
        let (procs, tcp, udp) = activity(Path::new("/proc"));
        let mut sample = json!({
            "procs": procs, "tcp": tcp, "udp": udp, "cpu": cpu,
            "ram": 100.0 * used / total, "ramUsed": used / GIB,
            "memoryGiB": (total / GIB * 100.0).round() / 100.0,
            "disk": 100.0 * disk_used / disk_total, "diskUsed": disk_used / GIB,
            "diskGiB": (disk_total / GIB * 100.0).round() / 100.0,
            "up": rate(current.tx, last.tx, elapsed), "down": rate(current.rx, last.rx, elapsed),
            "txBytes": current.tx, "rxBytes": current.rx,
        });
        sample
            .as_object_mut()
            .unwrap()
            .extend(self.fixed.as_object().unwrap().clone());
        self.prior = current;
        Ok(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_handle_counter_reset_and_short_windows() {
        assert_eq!(rate(900_000, 100_000, 2.0), Some(3.2));
        assert_eq!(rate(1, 100, 1.0), None);
        assert_eq!(rate(100, 1, 0.05), None);
    }

    #[test]
    fn socket_counts_use_only_inuse() {
        let stats = "TCP: inuse 3 orphan 1 tw 7 alloc 9\nUDP: inuse 0 mem 2\nUDPLITE6: inuse 3";
        assert_eq!(in_use(stats, "TCP:"), Some(3));
        assert_eq!(in_use(stats, "UDP:"), Some(0));
        assert_eq!(in_use(stats, "UDP6:"), None);
    }
}
