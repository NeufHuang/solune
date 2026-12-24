// solagent —— 昼夕 Solune 资源采集 agent（Beszel CombinedData 子集协议）
// 纯 std、零 crate；后台 2s 采样缓存，HTTP `GET /` 即回 JSON。
// 用法: ./solagent [port=61210]
// 输出: {"info":{"cpu":%,"mp":%,"dp":%,"la":[1,5,15],"bb":B/s,"dt":°C,
//                "g":平均GPU占用%,"bat":[percent,state],"u":uptime_s,"v":"solagent/0.2.0"},
//       "stats":{"g":{"0":{"n":名称,"u":占用%,"mu":已用MB,"mt":总MB,"p":W,"t":°C},…}}}
// stats.g 为逐卡明细（0.2.0 新增，键与 beszel stats.g 同义）；无 GPU 数据时两字段都省略。
// 字段语义对齐 beszel internal/entities/system.Info（bb=速率和 B/s；
// mu/mt 为 MB（十进制），对齐 beszel BytesToMegabytes；bat state: 1=empty 2=full 3=charging 4=discharging 5=idle）。
// 采集: /proc/stat /proc/meminfo /proc/loadavg /proc/net/dev /proc/uptime
//       /proc/mounts+statvfs /sys/class/hwmon /sys/class/power_supply
//       GPU: nvidia-smi（存在时优先，逐卡 名称/占用/显存/功耗/温度）；
//            否则 /sys/class/drm/cardN/device/*（amdgpu 逐卡）；Intel 无纯 sysfs 占用源，暂不采。
// 环境变量: SOLAGENT_NO_GPU=1 关闭 GPU 采集（部分 amdgpu 的 gpu_busy_percent 读数失真）
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

const VERSION: &str = "solagent/0.2.0";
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

/// 单张 GPU 卡（mu/mt 单位 MB 十进制，p 单位 W，t 单位 °C；读不到即 None 省略）
#[derive(Debug, Clone)]
struct Gpu {
    name: String,
    usage: f64,
    mem_used_mb: Option<f64>,
    mem_total_mb: Option<f64>,
    power_w: Option<f64>,
    temp_c: Option<f64>,
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// 解析 nvidia-smi CSV（query 顺序：index,name,utilization.gpu,memory.used,memory.total,power.draw,temperature.gpu，
/// 显存单位 MiB → MB 十进制；[N/A]/[Not Supported] 视为缺失）
fn parse_nvidia_csv(txt: &str) -> Vec<Gpu> {
    let mut out: Vec<(usize, Gpu)> = Vec::new();
    for l in txt.lines() {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        if f.len() < 7 { continue; }
        let Ok(idx) = f[0].parse::<usize>() else { continue };
        let name = f[1]
            .strip_prefix("NVIDIA ").unwrap_or(f[1])
            .trim_end_matches(" Laptop GPU")
            .trim()
            .to_string();
        let num = |s: &str| s.parse::<f64>().ok();
        out.push((idx, Gpu {
            name,
            usage: num(f[2]).unwrap_or(0.0).clamp(0.0, 100.0),
            mem_used_mb: num(f[3]).map(|v| v.max(0.0) * 1.048576),
            mem_total_mb: num(f[4]).map(|v| v.max(0.0) * 1.048576),
            power_w: num(f[5]).filter(|v| *v >= 0.0),
            temp_c: num(f[6]).filter(|v| (0.0..=200.0).contains(v)),
        }));
    }
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, g)| g).collect()
}

/// amdgpu 温度：device/hwmon 下名为 amdgpu 的芯片，优先 edge 标签读数，否则首个合理值
fn gpu_temp_c(dev: &str) -> Option<f64> {
    let rd = std::fs::read_dir(format!("{dev}/hwmon")).ok()?;
    let mut dirs: Vec<String> = rd.flatten().map(|e| e.path().to_string_lossy().to_string()).collect();
    dirs.sort();
    let mut first: Option<f64> = None;
    for d in dirs {
        if !read(&format!("{d}/name")).trim().eq_ignore_ascii_case("amdgpu") { continue; }
        for i in 1..=8 {
            let Ok(v) = read(&format!("{d}/temp{i}_input")).trim().parse::<f64>() else { continue };
            let c = v / 1000.0;
            if !(0.0..=150.0).contains(&c) { continue; }
            if read(&format!("{d}/temp{i}_label")).trim().eq_ignore_ascii_case("edge") { return Some(c); }
            if first.is_none() { first = Some(c); }
        }
    }
    first
}

/// 遍历 /sys/class/drm（或测试桩目录）下的 cardN，收集每张 amdgpu 卡；没有 gpu_busy_percent 的卡跳过
fn amd_gpus_from(root: &str) -> Vec<Gpu> {
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new(); };
    let mut cards: Vec<String> = rd.flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.len() > 4 && n.starts_with("card") && n[4..].chars().all(|c| c.is_ascii_digit()))
        .collect();
    cards.sort();
    let mut out = Vec::new();
    for c in cards {
        let dev = format!("{root}/{c}/device");
        let Ok(u) = read(&format!("{dev}/gpu_busy_percent")).trim().parse::<f64>() else { continue };
        let mut name = read(&format!("{dev}/product_name")).trim().to_string();
        if name.is_empty() { name = "AMD GPU".into(); }
        let fnum = |p: &str| read(p).trim().parse::<f64>().ok();
        out.push(Gpu {
            name,
            usage: u.clamp(0.0, 100.0),
            mem_used_mb: fnum(&format!("{dev}/mem_info_vram_used")).map(|b| b.max(0.0) / 1e6),
            mem_total_mb: fnum(&format!("{dev}/mem_info_vram_total")).map(|b| b.max(0.0) / 1e6),
            power_w: fnum(&format!("{dev}/power1_average")).map(|uw| uw.max(0.0) / 1e6),
            temp_c: gpu_temp_c(&dev),
        });
    }
    out
}

fn nvidia_available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        std::process::Command::new("nvidia-smi")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// 带超时地执行外部命令并取 stdout（避免 nvidia-smi 偶发卡死拖垮采样线程）
fn run_cmd(bin: &str, args: &[&str], ms: u64) -> Option<String> {
    let mut child = std::process::Command::new(bin)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut so = child.stdout.take()?;
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = so.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    match rx.recv_timeout(Duration::from_millis(ms)) {
        Ok(buf) => { let _ = child.wait(); String::from_utf8(buf).ok() }
        Err(_) => { let _ = child.kill(); let _ = child.wait(); None }
    }
}

fn collect_gpus() -> Vec<Gpu> {
    if !gpu_enabled() { return Vec::new(); }
    if nvidia_available() {
        if let Some(txt) = run_cmd("nvidia-smi", &[
            "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,power.draw,temperature.gpu",
            "--format=csv,noheader,nounits",
        ], 4000) {
            let g = parse_nvidia_csv(&txt);
            if !g.is_empty() { return g; }
        }
    }
    amd_gpus_from("/sys/class/drm")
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

/// 组完整响应 JSON（可选字段缺失即省略，与 beszel omitzero 行为一致）
fn build_json(cpu: f64, bb: f64, gpus: &[Gpu]) -> String {
    let la = loadavg();
    let mut s = format!(
        "{{\"cpu\":{:.1},\"mp\":{:.1},\"dp\":{:.1},\"la\":[{:.2},{:.2},{:.2}],\"bb\":{:.0},\"u\":{},\"v\":\"{}\"",
        cpu, mem_percent(), disk_max_percent(), la[0], la[1], la[2], bb, uptime_s(), VERSION);
    if let Some(t) = dash_temp() { s.push_str(&format!(",\"dt\":{:.1}", t)); }
    if !gpus.is_empty() {
        let avg = gpus.iter().map(|g| g.usage).sum::<f64>() / gpus.len() as f64;
        s.push_str(&format!(",\"g\":{:.1}", avg));
    }
    if let Some((cap, st)) = battery() { s.push_str(&format!(",\"bat\":[{},{}]", cap, st)); }
    s.push('}'); // 闭合 info 对象（外层再拼可选 stats 段）
    let mut out = format!("{{\"info\":{}", s);
    if !gpus.is_empty() {
        out.push_str(",\"stats\":{\"g\":{");
        for (i, g) in gpus.iter().enumerate() {
            if i > 0 { out.push(','); }
            out.push_str(&format!("\"{}\":{{\"n\":\"{}\",\"u\":{:.1}", i, json_escape(&g.name), g.usage));
            if let Some(v) = g.mem_used_mb { out.push_str(&format!(",\"mu\":{:.1}", v)); }
            if let Some(v) = g.mem_total_mb { out.push_str(&format!(",\"mt\":{:.1}", v)); }
            if let Some(v) = g.power_w { out.push_str(&format!(",\"p\":{:.1}", v)); }
            if let Some(v) = g.temp_c { out.push_str(&format!(",\"t\":{:.1}", v)); }
            out.push('}');
        }
        out.push_str("}}");
    }
    out.push('}');
    out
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
    let gpus = collect_gpus();
    build_json(cpu_pct((t0, i0), (t1, i1)), net_rate(&n0, &n1, dur), &gpus)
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
        let gpus = collect_gpus();
        let json = build_json(cpu_pct((pt, pi), (t, i)), net_rate(&pn, &n, dur), &gpus);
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

    fn gpu(name: &str, usage: f64) -> Gpu {
        Gpu { name: name.into(), usage, mem_used_mb: None, mem_total_mb: None, power_w: None, temp_c: None }
    }

    #[test]
    fn parse_nvidia_csv_reads_every_gpu_and_converts_units() {
        let txt = "0, NVIDIA GeForce RTX 3080, 12, 5120, 10240, 85.2, 41\n\
                   1, NVIDIA GeForce RTX 3060, [N/A], 2048, 12288, [Not Supported], [N/A]\n\
                   garbage line\n";
        let g = parse_nvidia_csv(txt);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].name, "GeForce RTX 3080");
        assert!((g[0].usage - 12.0).abs() < 1e-9);
        assert!((g[0].mem_used_mb.unwrap() - 5120.0 * 1.048576).abs() < 1e-6);
        assert!((g[0].power_w.unwrap() - 85.2).abs() < 1e-9);
        assert!((g[0].temp_c.unwrap() - 41.0).abs() < 1e-9);
        assert_eq!(g[1].name, "GeForce RTX 3060");
        assert_eq!(g[1].usage, 0.0);
        assert!(g[1].power_w.is_none() && g[1].temp_c.is_none());
        assert!((g[1].mem_total_mb.unwrap() - 12288.0 * 1.048576).abs() < 1e-6);
    }

    #[test]
    fn parse_nvidia_csv_sorts_by_index() {
        let g = parse_nvidia_csv("2, A, 1, 1, 1, 1, 1\n0, B, 2, 1, 1, 1, 1\n");
        assert_eq!(g.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), vec!["B", "A"]);
    }

    #[test]
    fn amd_gpus_from_reads_each_card_and_skips_connectors() {
        let d = std::env::temp_dir().join(format!("solagent-test-{}", std::process::id()));
        let w = |p: &str, c: &str| {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        };
        w("card1/device/gpu_busy_percent", "7\n");
        w("card1/device/product_name", "AMD Radeon RX 6700 XT\n");
        w("card1/device/mem_info_vram_used", "2147483648\n");
        w("card1/device/mem_info_vram_total", "12884901888\n");
        w("card1/device/power1_average", "11250000\n");
        w("card1/device/hwmon/hwmon3/name", "amdgpu\n");
        w("card1/device/hwmon/hwmon3/temp1_label", "junction\n");
        w("card1/device/hwmon/hwmon3/temp1_input", "45000\n");
        w("card1/device/hwmon/hwmon3/temp2_label", "edge\n");
        w("card1/device/hwmon/hwmon3/temp2_input", "41000\n");
        w("card0/device/gpu_busy_percent", "33\n"); // 只有占用，其余文件缺失
        w("card0-DP-1/device/status", "connected\n"); // 接口目录没有 gpu_busy_percent，应跳过
        w("card0-eDP-1/status", "connected\n");
        let g = amd_gpus_from(d.to_str().unwrap());
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].name, "AMD GPU");
        assert_eq!(g[0].usage, 33.0);
        assert!(g[0].mem_total_mb.is_none() && g[0].power_w.is_none() && g[0].temp_c.is_none());
        assert_eq!(g[1].name, "AMD Radeon RX 6700 XT");
        assert!((g[1].mem_used_mb.unwrap() - 2147.483648).abs() < 1e-6);
        assert!((g[1].power_w.unwrap() - 11.25).abs() < 1e-9);
        assert!((g[1].temp_c.unwrap() - 41.0).abs() < 1e-9, "优先 edge 标签的温度");
    }

    #[test]
    fn build_json_emits_per_gpu_stats_and_average_usage() {
        let j = build_json(1.0, 2.0, &[gpu("A \"GPU\"", 12.0), gpu("B", 4.0)]);
        assert!(j.contains("\"g\":8.0"), "{j}");
        assert!(
            j.contains("\"stats\":{\"g\":{\"0\":{\"n\":\"A \\\"GPU\\\"\",\"u\":12.0},\"1\":{\"n\":\"B\",\"u\":4.0}}}"),
            "{j}"
        );
        let none = build_json(1.0, 2.0, &[]);
        assert!(!none.contains("\"g\":"), "{none}");
        assert!(!none.contains("\"stats\""), "{none}");
    }
}
