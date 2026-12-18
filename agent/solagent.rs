// solagent —— 昼夕 Solune 资源采集 agent（Beszel CombinedData 子集协议）
// 纯 std、零 crate；后台 2s 采样缓存，HTTP `GET /` 即回 JSON。
// 用法: ./solagent [port=61210]
// 输出: {"info":{"cpu":%,"mp":%,"dp":%,"la":[1,5,15],"bb":B/s,"dt":°C,"g":%,
//                "bat":[percent,state],"u":uptime_s,"v":"solagent/0.1.0"}}
// 字段语义对齐 beszel internal/entities/system.Info（bb=速率和 B/s；
// bat state: 1=empty 2=full 3=charging 4=discharging 5=idle）。
// 采集: /proc/stat /proc/meminfo /proc/loadavg /proc/net/dev /proc/uptime
//       /proc/mounts+statvfs /sys/class/hwmon /sys/class/power_supply /sys/class/drm
// 环境变量: SOLAGENT_NO_GPU=1 关闭 GPU 采集（部分 amdgpu 的 gpu_busy_percent 读数失真）
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

const VERSION: &str = "solagent/0.1.0";
// dt 代表温度优先芯片（避免把 drivetemp/acpitz 高温区当 CPU 温度）
const CPU_CHIPS: &[&str] = &["coretemp", "k10temp", "cpu_thermal", "zenpower", "soc_thermal"];

// glibc/musl 的 struct statvfs（x86_64 与 arm64 布局一致）
#[repr(C)]
struct Statvfs {
    f_bsize: u64, f_frsize: u64, f_blocks: u64, f_bfree: u64, f_bavail: u64,
    f_files: u64, f_ffree: u64, f_fsid: [i32; 2], f_flag: u64, f_namemax: u64,
    f_spare: [i32; 6],
}
extern "C" { fn statvfs(path: *const std::os::raw::c_char, buf: *mut Statvfs) -> i32; }

fn read(p: &str) -> String { std::fs::read_to_string(p).unwrap_or_default() }

fn cpu_times() -> (u64, u64) {
    let txt = read("/proc/stat");
    let l = txt.lines().find(|l| l.starts_with("cpu ")).unwrap_or("");
    let f: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    if f.len() < 5 { return (0, 0); }
    (f.iter().sum(), f[3] + f[4]) // total, idle+iowait
}

fn cpu_pct(prev: (u64, u64), cur: (u64, u64)) -> f64 {
    let (t0, i0) = prev;
    let (t1, i1) = cur;
    if t1 > t0 {
        (1.0 - i1.saturating_sub(i0) as f64 / (t1 - t0) as f64).clamp(0.0, 100.0) * 100.0
    } else { 0.0 }
}

fn mem_percent() -> f64 {
    let mut tot = 0f64;
    let mut avail = 0f64;
    let mut free = 0f64;
    for l in read("/proc/meminfo").lines() {
        if let Some((k, v)) = l.split_once(':') {
            if let Ok(n) = v.trim().trim_end_matches("kB").trim().parse::<f64>() {
                match k.trim() {
                    "MemTotal" => tot = n,
                    "MemAvailable" => avail = n,
                    "MemFree" => free = n,
                    _ => {}
                }
            }
        }
    }
    if tot > 0.0 { ((tot - if avail > 0.0 { avail } else { free }) / tot * 100.0).clamp(0.0, 100.0) } else { 0.0 }
}

/// 最大真实分区使用率（Glances 同口径：root 保留块不计入已用）
fn disk_max_percent() -> f64 {
    let real: &[&str] = &["ext4", "ext3", "ext2", "xfs", "btrfs", "f2fs", "vfat", "exfat", "ntfs"];
    let mut seen: HashMap<(u64, u64), bool> = HashMap::new();
    let mut max = 0f64;
    for l in read("/proc/mounts").lines() {
        let p: Vec<&str> = l.split_whitespace().collect();
        if p.len() < 3 || !p[0].starts_with("/dev/") || !real.contains(&p[2]) { continue; }
        let cpath = match std::ffi::CString::new(p[1]) { Ok(c) => c, Err(_) => continue };
        let mut st = Statvfs { f_bsize:0,f_frsize:0,f_blocks:0,f_bfree:0,f_bavail:0,
                               f_files:0,f_ffree:0,f_fsid:[0;2],f_flag:0,f_namemax:0,f_spare:[0;6] };
        unsafe { if statvfs(cpath.as_ptr(), &mut st) != 0 || st.f_blocks == 0 { continue; } }
        if seen.insert((st.f_blocks, st.f_bfree), true).is_some() { continue; } // bind/子卷去重
        let used = st.f_blocks.saturating_sub(st.f_bfree) as f64;
        let denom = used + st.f_bavail as f64;
        if denom > 0.0 { max = max.max((used / denom * 100.0).clamp(0.0, 100.0)); }
    }
    max
}

fn parse_net_dev(text: &str) -> HashMap<String, (u64, u64)> {
    let mut m = HashMap::new();
    for l in text.lines().skip(2) {
        if let Some((iface, rest)) = l.split_once(':') {
            let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if f.len() >= 9 { m.insert(iface.trim().to_string(), (f[0], f[8])); }
        }
    }
    m
}

/// 优先只留物理网卡，避免 bridge/veth/bond 等与底层端口重复计数；
/// 没有物理网卡（如容器/虚拟网络命名空间）时回退全部非 lo 接口。
fn filter_net_ifaces(
    all: HashMap<String, (u64, u64)>,
    is_physical: impl Fn(&str) -> bool,
) -> HashMap<String, (u64, u64)> {
    let has_physical = all.keys().any(|n| n != "lo" && is_physical(n));
    all.into_iter()
        .filter(|(n, _)| n != "lo" && (!has_physical || is_physical(n)))
        .collect()
}

fn net_times() -> HashMap<String, (u64, u64)> {
    let all = parse_net_dev(&read("/proc/net/dev"));
    filter_net_ifaces(all, |n| {
        std::path::Path::new(&format!("/sys/class/net/{}/device", n)).exists()
    })
}

/// 全网卡速率和 B/s（除 lo），= beszel BandwidthBytes 语义
fn net_rate(prev: &HashMap<String, (u64, u64)>, cur: &HashMap<String, (u64, u64)>, dur: f64) -> f64 {
    let mut sum = 0f64;
    for (n, (rx, tx)) in cur {
        if n == "lo" { continue; }
        let (prx, ptx) = prev.get(n).copied().unwrap_or((*rx, *tx));
        sum += rx.saturating_sub(prx) as f64 + tx.saturating_sub(ptx) as f64;
    }
    (sum / dur.max(0.05)).max(0.0)
}

/// 代表温度：优先 CPU 芯片，退首个合理值
fn dash_temp() -> Option<f64> {
    let mut all: Vec<(String, f64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/sys/class/hwmon") {
        for e in rd.flatten() {
            let d = e.path();
            let chip = read(&d.join("name").to_string_lossy()).trim().to_string();
            for i in 1..=12 {
                let vp = d.join(format!("temp{}_input", i));
                let v = read(&vp.to_string_lossy());
                if v.trim().is_empty() { break; }
                if let Ok(m) = v.trim().parse::<f64>() {
                    let c = m / 1000.0;
                    if (0.0..=150.0).contains(&c) { all.push((chip.clone(), c)); }
                }
            }
        }
    }
    for want in CPU_CHIPS {
        if let Some((_, t)) = all.iter().find(|(c, _)| c == want) { return Some(*t); }
    }
    // 无 CPU 芯片时退首个非硬盘温度，再退任意
    if let Some((_, t)) = all.iter().find(|(c, _)| c != "drivetemp") { return Some(*t); }
    all.first().map(|(_, t)| *t)
}

fn battery() -> Option<(u64, u64)> {
    let rd = std::fs::read_dir("/sys/class/power_supply").ok()?;
    let mut bats: Vec<String> = rd.flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("BAT"))
        .collect();
    bats.sort();
    let name = bats.first()?;
    let d = format!("/sys/class/power_supply/{}", name);
    let cap: u64 = read(&format!("{}/capacity", d)).trim().parse().ok()?;
    let st = read(&format!("{}/status", d));
    let state = match st.trim() {
        "Charging" => 3, "Discharging" => 4, "Full" => 2, "Not charging" => 5, _ => 1,
    };
    Some((cap.min(100), state))
}

fn gpu_pct() -> Option<f64> {
    let rd = std::fs::read_dir("/sys/class/drm").ok()?;
    let mut cards: Vec<String> = rd.flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("card") && !n.contains('-'))
        .collect();
    cards.sort();
    for c in cards {
        let v = read(&format!("/sys/class/drm/{}/device/gpu_busy_percent", c));
        if let Ok(p) = v.trim().parse::<f64>() { return Some(p.clamp(0.0, 100.0)); }
    }
    None
}

fn gpu_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("SOLAGENT_NO_GPU").as_deref(),
            Ok("1") | Ok("true") | Ok("yes")
        )
    })
}

fn loadavg() -> [f64; 3] {
    let f: Vec<f64> = read("/proc/loadavg").split_whitespace().take(3)
        .filter_map(|x| x.parse().ok()).collect();
    [f.first().copied().unwrap_or(0.0), f.get(1).copied().unwrap_or(0.0), f.get(2).copied().unwrap_or(0.0)]
}

fn uptime_s() -> u64 {
    read("/proc/uptime").split_whitespace().next()
        .and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0) as u64
}

/// 组 info JSON（可选字段缺失即省略，与 beszel omitzero 行为一致）
fn build_info(cpu: f64, bb: f64) -> String {
    let la = loadavg();
    let mut s = format!(
        "{{\"cpu\":{:.1},\"mp\":{:.1},\"dp\":{:.1},\"la\":[{:.2},{:.2},{:.2}],\"bb\":{:.0},\"u\":{},\"v\":\"{}\"",
        cpu, mem_percent(), disk_max_percent(), la[0], la[1], la[2], bb, uptime_s(), VERSION);
    if let Some(t) = dash_temp() { s.push_str(&format!(",\"dt\":{:.1}", t)); }
    if gpu_enabled() {
        if let Some(g) = gpu_pct() { s.push_str(&format!(",\"g\":{:.1}", g)); }
    }
    if let Some((cap, st)) = battery() { s.push_str(&format!(",\"bat\":[{},{}]", cap, st)); }
    s.push('}'); // 闭合 info 对象（外层 format 再包 {"info": ...}）
    format!("{{\"info\":{}}}", s)
}

/// 同步采一帧（首帧用；带 1s 差分窗口）
fn sample_once() -> String {
    let (t0, i0) = cpu_times();
    let n0 = net_times();
    let start = std::time::Instant::now();
    thread::sleep(Duration::from_secs(1));
    let (t1, i1) = cpu_times();
    let n1 = net_times();
    let dur = start.elapsed().as_secs_f64();
    build_info(cpu_pct((t0, i0), (t1, i1)), net_rate(&n0, &n1, dur))
}

fn sampler(cache: Arc<Mutex<String>>) {
    let (mut pt, mut pi) = cpu_times();
    let mut pn = net_times();
    let mut last = std::time::Instant::now();
    loop {
        thread::sleep(Duration::from_secs(2));
        let (t, i) = cpu_times();
        let n = net_times();
        let dur = last.elapsed().as_secs_f64();
        last = std::time::Instant::now();
        let json = build_info(cpu_pct((pt, pi), (t, i)), net_rate(&pn, &n, dur));
        if let Ok(mut c) = cache.lock() { *c = json; }
        pt = t; pi = i; pn = n;
    }
}

fn main() {
    let port: u16 = std::env::args().nth(1).and_then(|p| p.parse().ok()).unwrap_or(61210);
    let cache = Arc::new(Mutex::new(sample_once()));
    let c = cache.clone();
    thread::spawn(move || sampler(c));
    let ln = match TcpListener::bind(("0.0.0.0", port)) { Ok(l) => l, Err(e) => { eprintln!("bind :{} failed: {}", port, e); std::process::exit(1); } };
    eprintln!("{} on :{}", VERSION, port);
    for s in ln.incoming() {
        if let Ok(mut st) = s {
            let cache = cache.clone();
            thread::spawn(move || {
                let mut buf = [0u8; 1024];
                let _ = st.read(&mut buf); // 读掉请求行即可，不解析
                let body = cache.lock().map(|c| c.clone()).unwrap_or_else(|_| "{\"info\":{}}".into());
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                let _ = st.write_all(resp.as_bytes());
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_pct_computes_delta() {
        assert!((cpu_pct((100, 80), (200, 160)) - 20.0).abs() < 0.01);
        assert_eq!(cpu_pct((100, 80), (100, 80)), 0.0);
    }

    #[test]
    fn parse_net_dev_reads_rx_tx() {
        let txt = "Inter-|   Receive                                                |  Transmit\n\
             face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n\
                eth0: 1000 10 0 0 0 0 0 0 2000 20 0 0 0 0 0 0\n\
                  lo: 500 5 0 0 0 0 0 0 600 6 0 0 0 0 0 0\n";
        let m = parse_net_dev(txt);
        assert_eq!(m.get("eth0"), Some(&(1000, 2000)));
        assert_eq!(m.get("lo"), Some(&(500, 600)));
    }

    #[test]
    fn filter_net_ifaces_prefers_physical() {
        let mut all = HashMap::new();
        all.insert("eth0".to_string(), (1, 2));
        all.insert("br0".to_string(), (3, 4));
        all.insert("lo".to_string(), (5, 6));
        let filtered = filter_net_ifaces(all.clone(), |n| n == "eth0");
        assert_eq!(filtered.len(), 1);
        assert!(filtered.contains_key("eth0"));
        let fallback = filter_net_ifaces(all, |_| false);
        assert_eq!(fallback.len(), 2);
        assert!(!fallback.contains_key("lo"));
    }

    #[test]
    fn net_rate_ignores_loopback_and_wraps_delta() {
        let mut prev = HashMap::new();
        prev.insert("eth0".to_string(), (1000, 2000));
        prev.insert("lo".to_string(), (100, 200));
        let mut cur = HashMap::new();
        cur.insert("eth0".to_string(), (2024, 3000));
        cur.insert("lo".to_string(), (9999, 9999));
        let rate = net_rate(&prev, &cur, 1.0);
        assert!((rate - 2024.0).abs() < 0.01);
    }
}
