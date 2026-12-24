//! 资源监控数据层：hosts 配置、Beszel 协议解析、并发采集与失败状态缓存。
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const HTTP_TIMEOUT: Duration = Duration::from_secs(4);
pub const SSH_TIMEOUT: Duration = Duration::from_secs(5);
pub const ACTIVE_POLL: Duration = Duration::from_secs(5);
pub const IDLE_POLL: Duration = Duration::from_secs(30);
const FAIL_THRESHOLD: u32 = 2;

/// 资源页可见时 5s 刷新；隐藏时降到 30s，避免常驻无谓取数。
pub fn poll_interval(resource_page_visible: bool) -> Duration {
    if resource_page_visible {
        ACTIVE_POLL
    } else {
        IDLE_POLL
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSpec {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    InvalidUrl,
    Http,
    Parse,
    Ssh,
    Timeout,
}

/// 单台主机的资源数据（纯数据、可跨线程；界面侧再映射为 Slint ResRow）。
/// 字段与 `ui/dashboard.slint` 的 ResRow 一一对应（gpus 为逐卡明细行）。
#[derive(Debug, Clone, PartialEq)]
pub struct ResRow {
    pub name: String,
    pub cpu: f32,
    pub mem: f32,
    pub disk: f32,
    pub cpu_t: String,
    pub mem_t: String,
    pub disk_t: String,
    pub net_t: String,
    pub gpu_t: String,
    pub temp_t: String,
    pub detail: String,
    pub gpus: Vec<String>,
    pub online: bool,
    pub hot: bool,
    pub cpu_hot: bool,
    pub mem_hot: bool,
    pub disk_hot: bool,
    pub temp_hot: bool,
    pub stale: bool,
    pub status_t: String,
}

impl ProbeError {
    pub fn label(self) -> &'static str {
        match self {
            ProbeError::InvalidUrl => "地址无效",
            ProbeError::Http => "连接失败",
            ProbeError::Parse => "数据解析失败",
            ProbeError::Ssh => "SSH 连接失败",
            ProbeError::Timeout => "连接超时",
        }
    }
}

pub fn default_host() -> HostSpec {
    HostSpec {
        name: "fnOS本机".to_string(),
        url: "http://127.0.0.1:61210".to_string(),
    }
}

pub fn valid_host_name(n: &str) -> bool {
    let n = n.trim();
    !n.is_empty() && n.chars().count() <= 64 && !n.contains(['|', '\r', '\n'])
}

pub fn valid_host_url(u: &str) -> bool {
    if u.chars().count() > 2048 {
        return false;
    }
    let ok_prefix = u.starts_with("http://")
        || u.starts_with("https://")
        || u.starts_with("beszel+http://")
        || u.starts_with("beszel+ssh://");
    if !ok_prefix {
        return false;
    }
    !u.chars().any(|c| matches!(c, '|' | '\r' | '\n' | '\t' | ' ') || (c as u32) < 32)
}

/// 与设置页 `parse_hosts` 同口径：跳空/注释、按第一个 `|` 分割、trim、跳过非法行。
pub fn parse_hosts(text: &str) -> Vec<HostSpec> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((n, u)) = line.split_once('|') else {
            continue;
        };
        let (n, u) = (n.trim(), u.trim());
        if valid_host_name(n) && valid_host_url(u) {
            out.push(HostSpec {
                name: n.to_string(),
                url: u.to_string(),
            });
        }
    }
    out
}

/// 文件缺失/不可读时回退本地默认主机；文件存在时严格按内容（可为空列表）。
pub fn load_hosts_from(path: &str) -> Vec<HostSpec> {
    match std::fs::read_to_string(path) {
        Ok(t) => parse_hosts(&t),
        Err(_) => vec![default_host()],
    }
}

pub fn fmt_rate(bytes_per_s: f64) -> String {
    if bytes_per_s >= 1024.0 * 1024.0 {
        format!("{:.1}MB/s", bytes_per_s / 1024.0 / 1024.0)
    } else if bytes_per_s >= 1024.0 {
        format!("{:.0}KB/s", bytes_per_s / 1024.0)
    } else if bytes_per_s > 0.0 {
        format!("{:.0}B/s", bytes_per_s)
    } else {
        String::new()
    }
}

/// 四舍五入到整数（避免 {:.0} 的“银行家舍入”把 18.5 显示成 18）
fn r0(v: f64) -> String {
    format!("{}", (v + 0.5).floor())
}

/// GPU 名称去掉厂商前缀，卡片宽度有限
fn short_gpu_name(n: &str) -> String {
    let s = n.trim();
    for p in ["Intel(R) ", "NVIDIA ", "AMD "] {
        if let Some(x) = s.strip_prefix(p) {
            return x.trim().to_string();
        }
    }
    s.to_string()
}

pub fn offline_row(name: &str, reason: &str) -> ResRow {
    ResRow {
        name: name.into(),
        cpu: 0.0,
        mem: 0.0,
        disk: 0.0,
        cpu_t: "--".into(),
        mem_t: "--".into(),
        disk_t: "--".into(),
        net_t: "".into(),
        gpu_t: "".into(),
        temp_t: "".into(),
        detail: reason.into(),
        gpus: Vec::new(),
        online: false,
        hot: false,
        cpu_hot: false,
        mem_hot: false,
        disk_hot: false,
        temp_hot: false,
        stale: false,
        status_t: "离线".into(),
    }
}

// hosts 行 URL 的数据源（Glances 支持已移除，2026-12-18）：
//   http(s)://...          → 轻量 Agent solagent（GET / 即回 beszel info JSON）
//   beszel+http://...      → 同上（旧写法，兼容存量行）
//   beszel+ssh://host:port → beszel 官方 agent（ssh 直拉 legacy JSON）
#[derive(Debug)]
pub enum HostKind {
    BeszelHttp,
    BeszelSsh,
}

pub fn host_kind(url: &str) -> (HostKind, &str) {
    if let Some(addr) = url.strip_prefix("beszel+ssh://") {
        return (HostKind::BeszelSsh, addr);
    }
    if let Some(rest) = url.strip_prefix("beszel+") {
        return (HostKind::BeszelHttp, rest);
    }
    (HostKind::BeszelHttp, url)
}

pub fn ssh_addr(addr: &str) -> Option<(&str, &str)> {
    let (h, p) = addr.rsplit_once(':')?;
    if h.is_empty() || p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((h, p))
}

fn beszel_key_file() -> String {
    std::env::var("SOLUNE_BESZEL_KEY").unwrap_or_else(|_| {
        format!(
            "{}/.config/beszel_agent_key",
            std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())
        )
    })
}

fn ssh_control_path() -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("solune-resmon-ssh-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        dir.join("%C").to_string_lossy().into_owned()
    })
}

fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build())
}

fn fetch_beszel_http(rest: &str) -> Result<Value, ProbeError> {
    let resp = http_agent()
        .get(rest)
        .timeout(HTTP_TIMEOUT)
        .call()
        .map_err(|_| ProbeError::Http)?;
    resp.into_json::<Value>().map_err(|_| ProbeError::Parse)
}

/// ssh 直拉 beszel 官方 agent（legacy 分支：非 beszel 版本串客户端 → 一次性 JSON）。
/// 除 ConnectTimeout 外另有硬超时：连上后 agent 不返回时杀子进程，避免卡住整轮轮询。
fn fetch_beszel_ssh(addr: &str, timeout: Duration) -> Result<Value, ProbeError> {
    fetch_beszel_ssh_with(addr, timeout, "ssh")
}

fn fetch_beszel_ssh_with(addr: &str, timeout: Duration, ssh_bin: &str) -> Result<Value, ProbeError> {
    let (host, port) = ssh_addr(addr).ok_or(ProbeError::InvalidUrl)?;
    let key = beszel_key_file();
    let mut child = Command::new(ssh_bin)
        .arg("-i")
        .arg(&key)
        .arg("-p")
        .arg(port)
        .arg("-o")
        .arg(format!("ControlPath={}", ssh_control_path()))
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "ConnectTimeout=4",
            "-o",
            "ServerAliveInterval=1",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ControlMaster=auto",
            "-o",
            "ControlPersist=30",
        ])
        .arg(format!("solune@{}", host))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ProbeError::Ssh)?;
    // 边等子进程退出边读 stdout：输出超过管道缓冲（64KB）时若先等退出会互锁到超时。
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut s) = stdout {
            let _ = s.read_to_end(&mut out);
        }
        out
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return Err(ProbeError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(ProbeError::Ssh);
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(ProbeError::Ssh);
    }
    serde_json::from_slice(&out).map_err(|_| ProbeError::Parse)
}

// beszel 电池充电状态枚举（源码 internal/hub/mcp/tools.go batteryStateNames）
const BAT_STATE: [&str; 6] = ["未知", "空", "已充满", "充电中", "放电中", "待机"];

/// 解析 Beszel CombinedData 子集（info.*）→ ResRow。
/// 字段全部防御性可选：缺失/坏值按 0/空处理，只要 JSON 可解析即 online。
pub fn parse_beszel(name: &str, v: &Value) -> ResRow {
    let info = &v["info"];
    // 逐卡 GPU（beszel stats.g / solagent 0.2+）：键为卡序号（"0"/"i0"/"n1" 等），
    // 字段 n=名称 u=占用% mu/mt=显存MB p=功耗W t=温度°C，除 n/u 外全部可选
    let mut gstats: Vec<(u32, String, f64, Option<f64>, Option<f64>, Option<f64>, Option<f64>)> =
        match &v["stats"]["g"] {
            Value::Object(map) => map
                .iter()
                .filter_map(|(k, g)| {
                    let digits: String = k
                        .chars()
                        .skip_while(|c| !c.is_ascii_digit())
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    let ord = digits.parse::<u32>().unwrap_or(u32::MAX);
                    let name = short_gpu_name(g["n"].as_str().unwrap_or(""));
                    let name = if name.is_empty() { format!("GPU {k}") } else { name };
                    let usage = g["u"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0);
                    let pos = |key: &str| {
                        g[key].as_f64().filter(|x| *x >= 0.0)
                    };
                    Some((ord, name, usage, pos("mu"), pos("mt"), pos("p"), pos("t")))
                })
                .collect(),
            _ => Vec::new(),
        };
        gstats.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let cpu = info["cpu"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0) as f32;
    let mem = info["mp"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0) as f32;
    let disk = info["dp"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0) as f32;
    let load1 = info["la"].get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
    // bb = 全网卡速率和 B/s（beszel BandwidthBytes 语义）
    let net_t = fmt_rate(info["bb"].as_f64().unwrap_or(0.0).max(0.0));
    // dt = 代表温度；超出合理范围丢弃
    let dt = info["dt"].as_f64().filter(|t| (0.0..=150.0).contains(t));
    let temp_t = dt.map(|t| format!("{:.0}\u{00b0}C", t)).unwrap_or_default();
    // 底部摘要与逐卡明细：优先 stats.g 逐卡；缺失时回退 info.g 汇总值
    let (gpu_t, gpu_lines) = if !gstats.is_empty() {
        let head = if gstats.len() == 1 {
            format!("GPU{}%", r0(gstats[0].2))
        } else {
            format!(
                "GPU×{} {}",
                gstats.len(),
                gstats
                    .iter()
                    .map(|g| format!("{}%", r0(g.2)))
                    .collect::<Vec<_>>()
                    .join(" · ")
            )
        };
        let mut lines: Vec<String> = gstats
            .iter()
            .map(|(ord, gname, u, mu, mt, p, t)| {
                let mut s = format!("GPU{ord}  {gname}  {}%", r0(*u));
                if let (Some(mu), Some(mt)) = (mu, mt) {
                    s.push_str(&format!("  {:.1}/{:.1}GB", mu / 1000.0, mt / 1000.0));
                }
                if let Some(p) = p {
                    s.push_str(&format!("  {}W", r0(*p)));
                }
                if let Some(t) = t {
                    s.push_str(&format!("  {}\u{00b0}C", r0(*t)));
                }
                s
            })
            .collect();
        if lines.len() > 3 {
            let hidden = lines.len() - 2;
            lines.truncate(2);
            lines.push(format!("+{hidden} 更多"));
        }
        (head, lines)
    } else {
        (
            info["g"]
                .as_f64()
                .filter(|g| (0.0..=100.0).contains(g))
                .map(|g| format!("GPU{:.0}%", g))
                .unwrap_or_default(),
            Vec::new(),
        )
    };
    let batt_s = match (
        info["bat"].get(0).and_then(|x| x.as_u64()),
        info["bat"].get(1).and_then(|x| x.as_u64()),
    ) {
        (Some(p), Some(st)) => format!(
            "电池{}%({})",
            p.min(100),
            BAT_STATE.get(st as usize).unwrap_or(&"未知")
        ),
        _ => String::new(),
    };
    // 温度改由底部指标行展示，detail 不再重复
    let detail = format!("负载{:.2}  {}", load1, batt_s).trim().to_string();
    let cpu_hot = cpu > 90.0;
    let mem_hot = mem > 90.0;
    let disk_hot = disk > 90.0;
    let temp_hot = dt.map(|t| t > 80.0).unwrap_or(false);
    let hot = cpu_hot || mem_hot || disk_hot || temp_hot;
    ResRow {
        name: name.into(),
        cpu,
        mem,
        disk,
        cpu_t: format!("{:.0}%", cpu).as_str().into(),
        mem_t: format!("{:.0}%", mem).as_str().into(),
        disk_t: format!("{:.0}%", disk).as_str().into(),
        net_t: net_t.as_str().into(),
        gpu_t: gpu_t.as_str().into(),
        temp_t: temp_t.as_str().into(),
        detail: detail.as_str().into(),
        gpus: gpu_lines,
        online: true,
        hot,
        cpu_hot,
        mem_hot,
        disk_hot,
        temp_hot,
        stale: false,
        status_t: "在线".into(),
    }
}

pub fn probe_host(name: &str, url: &str) -> Result<ResRow, ProbeError> {
    let (kind, rest) = host_kind(url);
    let v = match kind {
        HostKind::BeszelHttp => fetch_beszel_http(rest)?,
        HostKind::BeszelSsh => fetch_beszel_ssh(rest, SSH_TIMEOUT)?,
    };
    Ok(parse_beszel(name, &v))
}

/// 单机探测（失败返回离线行），供单测。
#[cfg(test)]
pub fn probe_row(name: &str, url: &str) -> ResRow {
    match probe_host(name, url) {
        Ok(r) => r,
        Err(e) => offline_row(name, e.label()),
    }
}

fn fetch_all(hosts: &[HostSpec]) -> Vec<Result<ResRow, ProbeError>> {
    if hosts.is_empty() {
        return Vec::new();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = hosts
            .iter()
            .map(|h| scope.spawn(move || probe_host(&h.name, &h.url)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(Err(ProbeError::Http)))
            .collect()
    })
}

#[derive(Debug)]
struct HostState {
    name: String,
    url: String,
    last_good: Option<ResRow>,
    fail_count: u32,
}

impl HostState {
    fn new(h: &HostSpec) -> Self {
        Self {
            name: h.name.clone(),
            url: h.url.clone(),
            last_good: None,
            fail_count: 0,
        }
    }
}

/// 失败按次数降级：首次失败保留上次数据并标「重连中」，连续失败到阈值才显示离线。
fn apply_probe(st: &mut HostState, res: Result<ResRow, ProbeError>, threshold: u32) -> ResRow {
    match res {
        Ok(row) => {
            st.fail_count = 0;
            st.last_good = Some(row.clone());
            row
        }
        Err(err) => {
            st.fail_count = st.fail_count.saturating_add(1);
            if st.fail_count < threshold {
                if let Some(prev) = &st.last_good {
                    let mut row = prev.clone();
                    row.online = false;
                    row.stale = true;
                    row.status_t = "重连中".into();
                    return row;
                }
            }
            offline_row(&st.name, err.label())
        }
    }
}

pub struct Monitor {
    hosts: Vec<HostSpec>,
    states: Vec<HostState>,
    threshold: u32,
}

impl Monitor {
    pub fn new(hosts: Vec<HostSpec>) -> Self {
        let states = hosts.iter().map(HostState::new).collect();
        Self {
            hosts,
            states,
            threshold: FAIL_THRESHOLD,
        }
    }

    /// hosts 热加载：同地址保留上次数据，新增主机从头采集。
    pub fn set_hosts(&mut self, hosts: Vec<HostSpec>) {
        let mut old = std::mem::take(&mut self.states);
        let mut new_states = Vec::with_capacity(hosts.len());
        for h in &hosts {
            if let Some(pos) = old.iter().position(|s| s.url == h.url) {
                let mut st = old.remove(pos);
                st.name = h.name.clone();
                new_states.push(st);
            } else {
                new_states.push(HostState::new(h));
            }
        }
        self.hosts = hosts;
        self.states = new_states;
    }

    pub fn poll(&mut self) -> Vec<ResRow> {
        let results = fetch_all(&self.hosts);
        let threshold = self.threshold;
        self.states
            .iter_mut()
            .zip(results)
            .map(|(st, res)| apply_probe(st, res, threshold))
            .collect()
    }
}

/// 仅当界面可见数据变化时才重建 Slint 模型。
pub fn row_sig(rows: &[ResRow]) -> String {
    let mut s = String::new();
    for r in rows {
        s.push_str(&format!(
            "{}|{}|{}|{}|{:.1}|{:.1}|{:.1}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
            r.name.as_str(),
            r.cpu_t.as_str(),
            r.mem_t.as_str(),
            r.disk_t.as_str(),
            r.cpu,
            r.mem,
            r.disk,
            r.net_t.as_str(),
            r.gpu_t.as_str(),
            r.temp_t.as_str(),
            r.detail.as_str(),
            r.gpus.join(";"),
            r.online,
            r.stale,
            r.status_t.as_str(),
            r.cpu_hot,
            r.mem_hot,
            r.disk_hot,
            r.temp_hot,
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn host_kind_dispatch_and_strip() {
        let (k, u) = host_kind("http://1.2.3.4:61210");
        assert!(matches!(k, HostKind::BeszelHttp));
        assert_eq!(u, "http://1.2.3.4:61210");
        let (k, u) = host_kind("https://nas:61210");
        assert!(matches!(k, HostKind::BeszelHttp));
        assert_eq!(u, "https://nas:61210");
        let (k, u) = host_kind("beszel+http://1.2.3.4:61210");
        assert!(matches!(k, HostKind::BeszelHttp));
        assert_eq!(u, "http://1.2.3.4:61210");
        let (k, u) = host_kind("beszel+ssh://1.2.3.4:18189");
        assert!(matches!(k, HostKind::BeszelSsh));
        assert_eq!(u, "1.2.3.4:18189");
        // 未知 beszel+ 前缀：剥掉 beszel+ 后按原样走 ureq，自然 offline 不 panic
        let (k, u) = host_kind("beszel+ftp://x");
        assert!(matches!(k, HostKind::BeszelHttp));
        assert_eq!(u, "ftp://x");
    }

    #[test]
    fn parse_hosts_matches_settings_rules() {
        let txt = "\
            # comment\n\
            \n\
            本机|http://127.0.0.1:61210\n\
            坏名||http://127.0.0.1\n\
            坏地址|ftp://x\n\
            带空格|http://a b\n\
            远端 | beszel+ssh://1.2.3.4:45676 \n\
            缺分隔符\n";
        let hosts = parse_hosts(txt);
        assert_eq!(
            hosts,
            vec![
                HostSpec { name: "本机".into(), url: "http://127.0.0.1:61210".into() },
                HostSpec { name: "远端".into(), url: "beszel+ssh://1.2.3.4:45676".into() },
            ]
        );
        assert_eq!(parse_hosts("").len(), 0);
        assert_eq!(load_hosts_from("/nonexistent/solune_hosts_test"), vec![default_host()]);
        let p = std::env::temp_dir().join(format!("solune_hosts_empty_{}", std::process::id()));
        std::fs::write(&p, "").unwrap();
        assert!(load_hosts_from(p.to_string_lossy().as_ref()).is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn parse_beszel_full_row() {
        let v = json!({"info":{"cpu":11.4,"mp":32.1,"dp":37.4,"la":[0.73,0.58,0.51],
            "bb":20296,"dt":44.0,"g":12.0,"bat":[96,5],"u":54391,"v":"solagent/0.1.0"}});
        let r = parse_beszel("测试机", &v);
        assert!(r.online);
        assert!(!r.stale);
        assert_eq!(r.status_t.as_str(), "在线");
        assert!((r.cpu - 11.4).abs() < 0.05);
        assert!((r.mem - 32.1).abs() < 0.05);
        assert!((r.disk - 37.4).abs() < 0.05);
        assert_eq!(r.net_t.as_str(), "20KB/s");
        assert_eq!(r.temp_t.as_str(), "44\u{00b0}C");
        assert_eq!(r.gpu_t.as_str(), "GPU12%");
        assert!(r.detail.contains("负载0.73"), "detail={}", r.detail);
        assert!(r.detail.contains("电池96%(待机)"), "detail={}", r.detail);
        assert!(!r.detail.contains("\u{00b0}C"), "detail 不应重复温度: {}", r.detail);
        assert!(!r.hot);
        assert!(!r.cpu_hot && !r.mem_hot && !r.disk_hot && !r.temp_hot);
    }

    #[test]
    fn parse_beszel_missing_fields_stays_online() {
        let r = parse_beszel("空", &json!({"info":{}}));
        assert!(r.online);
        assert_eq!(r.cpu, 0.0);
        assert_eq!(r.net_t.as_str(), "");
        assert_eq!(r.temp_t.as_str(), "");
        assert!(!r.detail.contains("电池"));
        let r2 = parse_beszel("无info", &json!({}));
        assert!(r2.online);
    }

    #[test]
    fn parse_beszel_bad_values_no_panic() {
        let v = json!({"info":{"cpu":"x","bat":"y","la":[],"dt":-999,"bb":-5,"mp":null}});
        let r = parse_beszel("坏值", &v);
        assert!(r.online);
        assert_eq!(r.cpu, 0.0);
        assert_eq!(r.net_t.as_str(), "");
        assert_eq!(r.temp_t.as_str(), "");
        assert!(!r.detail.contains("电池"));
    }

    #[test]
    fn parse_beszel_hot_is_per_metric() {
        let cpu_hot = parse_beszel("热", &json!({"info":{"cpu":95.0,"mp":10.0,"dp":10.0,"dt":44.0}}));
        assert!(cpu_hot.hot && cpu_hot.cpu_hot);
        assert!(!cpu_hot.mem_hot && !cpu_hot.disk_hot && !cpu_hot.temp_hot);
        let temp_hot = parse_beszel("热", &json!({"info":{"dt":85.0}}));
        assert!(temp_hot.hot && temp_hot.temp_hot);
        assert!(!temp_hot.cpu_hot);
        let disk_hot = parse_beszel("热", &json!({"info":{"dp":92.0,"dt":64.0}}));
        assert!(disk_hot.disk_hot && !disk_hot.temp_hot);
    }

    #[test]
    fn parse_beszel_battery_states_and_gpu_zero() {
        for (st, txt) in [(1u64, "空"), (2, "已充满"), (3, "充电中"), (4, "放电中"), (5, "待机")] {
            let r = parse_beszel("b", &json!({"info":{"bat":[50, st]}}));
            assert!(r.detail.contains(txt), "state {} 应显示 {}，detail={}", st, txt, r.detail);
        }
        let r = parse_beszel("b", &json!({"info":{"bat":[50, 9]}}));
        assert!(r.detail.contains("电池50%(未知)"));
        let g0 = parse_beszel("b", &json!({"info":{"g":0.0}}));
        assert_eq!(g0.gpu_t.as_str(), "GPU0%");
        let no_g = parse_beszel("b", &json!({"info":{}}));
        assert_eq!(no_g.gpu_t.as_str(), "");
    }

    #[test]
    fn parse_beszel_reads_per_gpu_stats_sorted_by_index() {
        let v = json!({"info":{"cpu":1.0,"g":8.0},"stats":{"g":{
            "1":{"n":"GeForce RTX 3060","u":3.0,"mu":2000,"mt":12000,"p":18.5},
            "0":{"n":"GeForce RTX 3080","u":12.4,"mu":5000,"mt":10000,"p":85.2,"t":41.0}}}});
        let r = parse_beszel("h", &v);
        assert_eq!(r.gpu_t.as_str(), "GPU×2 12% · 3%");
        assert_eq!(r.gpus, vec![
            "GPU0  GeForce RTX 3080  12%  5.0/10.0GB  85W  41°C",
            "GPU1  GeForce RTX 3060  3%  2.0/12.0GB  19W",
        ]);
    }

    #[test]
    fn parse_beszel_single_gpu_line_omits_missing_values() {
        let v = json!({"info":{},"stats":{"g":{"i0":{"n":"Intel(R) UHD Graphics 630","u":7.0}}}});
        let r = parse_beszel("h", &v);
        assert_eq!(r.gpu_t.as_str(), "GPU7%");
        assert_eq!(r.gpus, vec!["GPU0  UHD Graphics 630  7%".to_string()]);
    }

    #[test]
    fn parse_beszel_falls_back_to_info_g_without_per_gpu_stats() {
        let r = parse_beszel("b", &json!({"info":{"g":12.0}}));
        assert_eq!(r.gpu_t.as_str(), "GPU12%");
        assert!(r.gpus.is_empty());
    }

    #[test]
    fn row_sig_changes_when_gpu_lines_change() {
        let a = parse_beszel("h", &json!({"stats":{"g":{"0":{"n":"A","u":1.0}}}}));
        let mut b = parse_beszel("h", &json!({"stats":{"g":{"0":{"n":"A","u":1.0}}}}));
        assert_eq!(row_sig(&[a.clone()]), row_sig(&[b.clone()]));
        b.gpus = vec!["GPU0  A  2%".into()];
        assert_ne!(row_sig(&[a]), row_sig(&[b]));
    }

    #[test]
    fn ssh_addr_split() {
        assert_eq!(ssh_addr("1.2.3.4:18189"), Some(("1.2.3.4", "18189")));
        assert_eq!(ssh_addr("host.local:45676"), Some(("host.local", "45676")));
        assert_eq!(ssh_addr("1.2.3.4"), None);
        assert_eq!(ssh_addr("1.2.3.4:"), None);
        assert_eq!(ssh_addr("1.2.3.4:port"), None);
    }

    #[test]
    fn failure_debounces_and_keeps_last_good() {
        let good = parse_beszel("机", &json!({"info":{"cpu":11.4,"mp":32.1,"dp":37.4,"bb":20296}}));
        let mut st = HostState::new(&HostSpec { name: "机".into(), url: "http://x".into() });
        let first = apply_probe(&mut st, Err(ProbeError::Http), 2);
        assert!(!first.online);
        assert!(!first.stale);
        assert_eq!(first.detail.as_str(), "连接失败");
        let ok = apply_probe(&mut st, Ok(good.clone()), 2);
        assert!(ok.online && !ok.stale);
        let stale = apply_probe(&mut st, Err(ProbeError::Timeout), 2);
        assert!(!stale.online && stale.stale);
        assert_eq!(stale.status_t.as_str(), "重连中");
        assert_eq!(stale.cpu_t.as_str(), good.cpu_t.as_str());
        let offline = apply_probe(&mut st, Err(ProbeError::Timeout), 2);
        assert!(!offline.online && !offline.stale);
        assert_eq!(offline.status_t.as_str(), "离线");
        assert_eq!(offline.detail.as_str(), "连接超时");
        assert_eq!(offline.cpu_t.as_str(), "--");
    }

    #[test]
    fn row_sig_changes_only_with_visible_data() {
        let a = parse_beszel("A", &json!({"info":{"cpu":11.4,"mp":32.1,"dp":37.4}}));
        let b = parse_beszel("A", &json!({"info":{"cpu":11.4,"mp":32.1,"dp":37.4}}));
        assert_eq!(row_sig(&[a.clone()]), row_sig(&[b]));
        let c = parse_beszel("A", &json!({"info":{"cpu":99.4,"mp":32.1,"dp":37.4}}));
        assert_ne!(row_sig(&[a]), row_sig(&[c]));
    }

    #[test]
    fn poll_interval_depends_on_page_visibility() {
        assert_eq!(poll_interval(true), Duration::from_secs(5));
        assert_eq!(poll_interval(false), Duration::from_secs(30));
    }

    /// 全链路：scheme 分发 → HTTP 取数 → beszel 解析 → ResRow（本地线程起 mock）
    #[test]
    fn probe_row_beszel_http_roundtrip() {
        use std::io::Write as _;
        use std::net::TcpListener;
        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = ln.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let body = r#"{"info":{"cpu":11.4,"mp":32.1,"dp":37.4,"la":[0.73,0.5,0.5],
                "bb":20296,"dt":44.0,"g":12.0,"bat":[96,5],"u":54391}}"#;
            if let Ok((mut s, _)) = ln.accept() {
                let mut buf = [0u8; 512];
                let _ = std::io::Read::read(&mut s, &mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body);
                let _ = s.write_all(resp.as_bytes());
            }
        });
        let r = probe_row("轻量机", &format!("beszel+http://127.0.0.1:{}", port));
        assert!(r.online);
        assert!((r.cpu - 11.4).abs() < 0.05);
        assert_eq!(r.cpu_t.as_str(), "11%");
        assert_eq!(r.mem_t.as_str(), "32%");
        assert_eq!(r.disk_t.as_str(), "37%");
        assert_eq!(r.net_t.as_str(), "20KB/s");
        assert_eq!(r.temp_t.as_str(), "44\u{00b0}C");
        assert_eq!(r.gpu_t.as_str(), "GPU12%");
        assert!(r.detail.contains("负载0.73") && r.detail.contains("电池96%(待机)"));

        let dead = probe_row("死机", "beszel+http://127.0.0.1:1");
        assert!(!dead.online);
        assert_eq!(dead.detail.as_str(), "连接失败");
        let dead2 = probe_row("死机2", "http://127.0.0.1:1");
        assert!(!dead2.online);
        assert_eq!(dead2.detail.as_str(), "连接失败");

        let ssh = probe_row("ssh死", "beszel+ssh://127.0.0.1:1");
        assert!(!ssh.online);
    }

    #[test]
    fn fetch_beszel_ssh_drains_large_stdout() {
        let dir = std::env::temp_dir().join(format!("solune_fake_ssh_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pad = "x".repeat(100 * 1024);
        let body = format!("{{\"info\":{{\"cpu\":1.5}},\"pad\":\"{}\"}}", pad);
        let script = dir.join("ssh");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s' '{}'\n", body)).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let res = fetch_beszel_ssh_with(
            "127.0.0.1:65535",
            Duration::from_secs(3),
            script.to_string_lossy().as_ref(),
        );
        let _ = std::fs::remove_dir_all(&dir);
        let v = res.expect("超过管道缓冲的输出应正常读完");
        assert_eq!(v["info"]["cpu"].as_f64(), Some(1.5));
    }
}
