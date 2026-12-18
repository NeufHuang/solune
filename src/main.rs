slint::include_modules!();

mod lunar;

use chrono::{Datelike, Local, Timelike};
use slint::{ModelRc, Timer, TimerMode, VecModel};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LAT: f64 = 23.1294;
const LON: f64 = 113.2644;
const HA: &str = "http://127.0.0.1:8123";
const CLIENT_ID: &str = "http://127.0.0.1:8123/";

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())
}
fn env_path(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
fn token_file() -> String {
    env_path("SOLUNE_TOKEN_FILE", "/opt/kiosk/ha_refresh_token")
}
fn hosts_file() -> String {
    env_path(
        "SOLUNE_HOSTS_FILE",
        &format!("{}/.config/kiosk_hosts", home_dir()),
    )
}
fn favorites_file() -> String {
    env_path(
        "SOLUNE_FAVORITES_FILE",
        &format!("{}/.config/kiosk_favorites", home_dir()),
    )
}
fn hidden_file() -> String {
    env_path(
        "SOLUNE_HIDDEN_FILE",
        &format!("{}/.config/kiosk_hidden", home_dir()),
    )
}
fn quickacts_file() -> String {
    env_path(
        "SOLUNE_QUICKACTS_FILE",
        &format!("{}/.config/kiosk_quickacts", home_dir()),
    )
}
fn notes_file() -> String {
    env_path(
        "SOLUNE_NOTES_FILE",
        &format!("{}/.config/kiosk_notes", home_dir()),
    )
}
fn config_file() -> String {
    env_path(
        "SOLUNE_CONFIG_FILE",
        &format!("{}/.config/solune.json", home_dir()),
    )
}

// ---------------- 运行期配置（fnOS 设置页写入，mtime 热读） ----------------
#[derive(Clone, serde::Deserialize)]
#[serde(default)]
struct PagesCfg {
    info: bool,
    devices: bool,
    resources: bool,
    life: bool,
    monitor: bool,
}
impl Default for PagesCfg {
    fn default() -> Self {
        Self { info: true, devices: true, resources: true, life: true, monitor: true }
    }
}
#[derive(Clone, serde::Deserialize)]
#[serde(default)]
struct SoluneCfg {
    pages: PagesCfg,
    rotate_seconds: i64,
    refresh_seconds: u64,
}
impl Default for SoluneCfg {
    fn default() -> Self {
        Self { pages: PagesCfg::default(), rotate_seconds: 0, refresh_seconds: 4 }
    }
}
impl SoluneCfg {
    fn sanitize(mut self) -> Self {
        // 全关时兜底保留信息页，避免黑屏
        if !(self.pages.info || self.pages.devices || self.pages.resources
            || self.pages.life || self.pages.monitor)
        {
            self.pages.info = true;
        }
        self.rotate_seconds = self.rotate_seconds.clamp(0, 3600);
        self.refresh_seconds = self.refresh_seconds.clamp(2, 30);
        self
    }
    fn enabled_pages(&self) -> Vec<i32> {
        let mut v = Vec::new();
        if self.pages.info { v.push(0); }
        if self.pages.devices { v.push(1); }
        if self.pages.resources { v.push(2); }
        if self.pages.life { v.push(3); }
        if self.pages.monitor { v.push(4); }
        v
    }
    fn next_page(&self, cur: i32) -> i32 {
        let en = self.enabled_pages();
        if en.is_empty() { return 0; }
        match en.iter().position(|&p| p == cur) {
            Some(i) => en[(i + 1) % en.len()],
            None => en[0],
        }
    }
}
fn load_cfg(path: &str) -> SoluneCfg {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<SoluneCfg>(&t).ok())
        .unwrap_or_default()
        .sanitize()
}
// 可区分「解析失败/文件缺失」的加载：返回 None 时调用方不推进 mtime，
// 避免外部 `>` 重定向半写时被读到坏值并粘滞（完整内容此后不再热加载）。
fn load_cfg_opt(path: &str) -> Option<SoluneCfg> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<SoluneCfg>(&t).ok())
        .map(|c| c.sanitize())
}
// 门铃跳转门控：监控页被禁用时不跳（避免闪到空页再被弹回）
fn doorbell_should_switch(doorbell: bool, monitor_enabled: bool) -> bool {
    doorbell && monitor_enabled
}
fn apply_cfg(ui: &Dashboard, c: &SoluneCfg) {
    ui.set_page_info_enabled(c.pages.info);
    ui.set_page_devices_enabled(c.pages.devices);
    ui.set_page_resources_enabled(c.pages.resources);
    ui.set_page_life_enabled(c.pages.life);
    ui.set_page_monitor_enabled(c.pages.monitor);
}
fn touch_now(lt: &std::sync::atomic::AtomicI64) {
    lt.store(Local::now().timestamp(), std::sync::atomic::Ordering::Relaxed);
}
// 自动轮播门控：开启轮播、距上次触摸、距上次翻页均超过间隔才切页
fn rotate_due(ts: i64, last_touch: i64, last_rotate: i64, rotate_seconds: i64) -> bool {
    rotate_seconds > 0
        && ts - last_touch >= rotate_seconds
        && ts - last_rotate >= rotate_seconds
}

const TOGGLE_DOMAINS: &[&str] = &[
    "switch", "input_boolean", "fan", "humidifier", "media_player", "cover", "light",
];
const SENSOR_CLASSES: &[&str] = &[
    "temperature", "humidity", "power", "energy", "battery", "illuminance",
    "carbon_dioxide", "pm25", "voltage", "current",
];
const ALARM_CLASSES: &[&str] = &[
    "moisture", "smoke", "gas", "door", "window", "tamper", "safety", "problem", "co",
];

// ---------------- 天气 ----------------
#[derive(Clone)]
struct Snapshot {
    temp: String,
    cond: String,
    m1: String,
    m2: String,
    aqi: String,
    hourly_text: String,
    fcast: Vec<FcastRow>,
    humidity: f64,
    sunrise_h: f64,
    sunset_h: f64,
}

fn wmo(code: i64) -> &'static str {
    match code {
        0 => "晴", 1 => "晴间多云", 2 => "多云", 3 => "阴",
        45 | 48 => "雾",
        51 | 53 | 55 | 56 | 57 => "毛毛雨",
        61 | 63 | 65 | 66 | 67 => "雨",
        71 | 73 | 75 | 77 => "雪",
        80 | 81 | 82 => "阵雨",
        85 | 86 => "阵雪",
        95 | 96 | 99 => "雷阵雨",
        _ => "未知",
    }
}
fn weekday_cn(i: u32) -> &'static str {
    const W: [&str; 7] = ["星期一", "星期二", "星期三", "星期四", "星期五", "星期六", "星期日"];
    W[(i % 7) as usize]
}
fn hhmm_to_h(s: &str) -> f64 {
    // "06:12" -> 6.2
    let mut it = s.split(':');
    let h: f64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
    let m: f64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
    h + m / 60.0
}

mod provider {
    use super::{hhmm_to_h, weekday_cn, wmo, Snapshot};
    use crate::FcastRow;
    use chrono::Datelike;
    use std::time::Duration;

    pub trait DataProvider {
        fn fetch(&self) -> Result<Snapshot, String>;
    }
    pub struct OpenMeteo {
        pub lat: f64,
        pub lon: f64,
    }
    impl DataProvider for OpenMeteo {
        fn fetch(&self) -> Result<Snapshot, String> {
            let url = format!(
                "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}\
&current=temperature_2m,relative_humidity_2m,apparent_temperature,weather_code,wind_speed_10m\
&daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset\
&timezone=Asia%2FShanghai&forecast_days=6&hourly=temperature_2m&forecast_hours=6",
                self.lat, self.lon
            );
            let v: serde_json::Value = ureq::get(&url)
                .timeout(Duration::from_secs(15))
                .call()
                .map_err(|e| e.to_string())?
                .into_json()
                .map_err(|e| e.to_string())?;
            let cur = &v["current"];
            let temp = format!("{:.0}\u{00b0}", cur["temperature_2m"].as_f64().unwrap_or(0.0));
            let cond = wmo(cur["weather_code"].as_i64().unwrap_or(-1)).to_string();
            let feel = cur["apparent_temperature"].as_f64().unwrap_or(0.0);
            let hum = cur["relative_humidity_2m"].as_f64().unwrap_or(0.0);
            let wind = cur["wind_speed_10m"].as_f64().unwrap_or(0.0);
            let daily = &v["daily"];
            let tmax = daily["temperature_2m_max"][0].as_f64().unwrap_or(0.0);
            let tmin = daily["temperature_2m_min"][0].as_f64().unwrap_or(0.0);
            let sunrise_s = daily["sunrise"][0].as_str().unwrap_or("");
            let sunset_s = daily["sunset"][0].as_str().unwrap_or("");
            let sunrise = sunrise_s.get(11..16).unwrap_or("").to_string();
            let sunset = sunset_s.get(11..16).unwrap_or("").to_string();
            let m1 = format!(
                "最高 {:.0}\u{00b0}    最低 {:.0}\u{00b0}    体感 {:.0}\u{00b0}",
                tmax, tmin, feel
            );
            let m2 = format!(
                "湿度 {:.0}%    风 {:.0}km/h    日出 {}    日落 {}",
                hum, wind, sunrise, sunset
            );
            let mut fcast = Vec::new();
            let times = daily["time"].as_array().cloned().unwrap_or_default();
            let codes = daily["weather_code"].as_array().cloned().unwrap_or_default();
            let his = daily["temperature_2m_max"].as_array().cloned().unwrap_or_default();
            let los = daily["temperature_2m_min"].as_array().cloned().unwrap_or_default();
            for i in 0..times.len().min(5) {
                let label = if i == 0 {
                    "今天".to_string()
                } else if i == 1 {
                    "明天".to_string()
                } else {
                    chrono::NaiveDate::parse_from_str(times[i].as_str().unwrap_or(""), "%Y-%m-%d")
                        .map(|d| weekday_cn(d.weekday().num_days_from_monday()).to_string())
                        .unwrap_or_default()
                };
                let c = wmo(codes[i].as_i64().unwrap_or(-1)).to_string();
                let range = format!(
                    "{:.0}\u{00b0}/{:.0}\u{00b0}",
                    his[i].as_f64().unwrap_or(0.0),
                    los[i].as_f64().unwrap_or(0.0)
                );
                fcast.push(FcastRow {
                    day: label.as_str().into(),
                    cond: c.as_str().into(),
                    range: range.as_str().into(),
                });
            }
            // 空气质量
            let aqi = {
                let url = format!("https://air-quality-api.open-meteo.com/v1/air-quality?latitude={}&longitude={}&current=pm2_5,pm10,european_aqi&timezone=Asia%2FShanghai", self.lat, self.lon);
                let mut s = String::new();
                if let Ok(r) = ureq::get(&url).timeout(Duration::from_secs(10)).call() {
                    if let Ok(v2) = r.into_json::<serde_json::Value>() {
                        let e = v2["current"]["european_aqi"].as_f64().unwrap_or(-1.0);
                        let pm = v2["current"]["pm2_5"].as_f64().unwrap_or(0.0);
                        let cat = if e < 0.0 {
                            "未知"
                        } else if e <= 20.0 {
                            "优"
                        } else if e <= 40.0 {
                            "良"
                        } else if e <= 60.0 {
                            "轻度污染"
                        } else if e <= 80.0 {
                            "中度污染"
                        } else if e <= 100.0 {
                            "重度污染"
                        } else {
                            "严重污染"
                        };
                        s = format!("空气 {} {}   PM2.5 {:.0}", e.max(0.0), cat, pm);
                    }
                }
                s
            };
            // 逐小时
            let mut hourly_text = String::new();
            if let Some(h) = v.get("hourly") {
                let times = h["time"].as_array().cloned().unwrap_or_default();
                let temps = h["temperature_2m"].as_array().cloned().unwrap_or_default();
                let mut parts: Vec<String> = Vec::new();
                for i in 0..times.len().min(temps.len()).min(6) {
                    let hh = times[i].as_str().unwrap_or("").get(11..13).unwrap_or("");
                    let tv = temps[i].as_f64().unwrap_or(0.0);
                    parts.push(format!("{}时{:.0}\u{00b0}", hh, tv));
                }
                if !parts.is_empty() {
                    hourly_text = format!("逐小时  {}", parts.join("   "));
                }
            }
            Ok(Snapshot {
                temp,
                cond,
                m1,
                m2,
                aqi,
                hourly_text,
                fcast,
                humidity: hum,
                sunrise_h: hhmm_to_h(&sunrise),
                sunset_h: hhmm_to_h(&sunset),
            })
        }
    }
}

// ---------------- HA 客户端 ----------------
struct HaClient {
    rt: String,
    at: String,
}
impl HaClient {
    fn new(rt: String) -> Self {
        HaClient { rt, at: String::new() }
    }
    fn mint(&mut self) -> Result<(), String> {
        let v: serde_json::Value = ureq::post(&format!("{HA}/auth/token"))
            .timeout(Duration::from_secs(10))
            .send_form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", self.rt.as_str()),
                ("client_id", CLIENT_ID),
            ])
            .map_err(|e| e.to_string())?
            .into_json()
            .map_err(|e| e.to_string())?;
        self.at = v["access_token"].as_str().unwrap_or("").to_string();
        if self.at.is_empty() {
            return Err("no access token".into());
        }
        Ok(())
    }
    fn states(&mut self) -> Result<Vec<serde_json::Value>, String> {
        if self.at.is_empty() {
            self.mint()?;
        }
        let url = format!("{HA}/api/states");
        let get = |at: &str| {
            ureq::get(url.as_str())
                .timeout(Duration::from_secs(10))
                .set("Authorization", &format!("Bearer {at}"))
                .call()
        };
        let resp = match get(&self.at) {
            Ok(r) => r,
            Err(ureq::Error::Status(401, _)) => {
                self.mint()?;
                get(&self.at).map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        let v: serde_json::Value = resp.into_json().map_err(|e| e.to_string())?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }
    fn call(&mut self, domain: &str, service: &str, entity: &str) -> Result<(), String> {
        self.call_data(domain, service, serde_json::json!({ "entity_id": entity }))
    }
    fn call_data(
        &mut self,
        domain: &str,
        service: &str,
        body: serde_json::Value,
    ) -> Result<(), String> {
        if self.at.is_empty() {
            self.mint()?;
        }
        let url = format!("{HA}/api/services/{domain}/{service}");
        let send = |at: &str| {
            ureq::post(url.as_str())
                .timeout(Duration::from_secs(10))
                .set("Authorization", &format!("Bearer {at}"))
                .send_json(body.clone())
        };
        match send(&self.at) {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(401, _)) => {
                self.mint()?;
                send(&self.at).map(|_| ()).map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        }
    }
    fn get_bytes(&mut self, url: &str) -> Option<Vec<u8>> {
        if self.at.is_empty() {
            let _ = self.mint();
        }
        let get = |at: &str| {
            ureq::get(url)
                .timeout(Duration::from_secs(8))
                .set("Authorization", &format!("Bearer {at}"))
                .call()
        };
        let resp = match get(&self.at) {
            Ok(r) => r,
            Err(ureq::Error::Status(401, _)) => {
                let _ = self.mint();
                match get(&self.at) {
                    Ok(r) => r,
                    Err(_) => return None,
                }
            }
            Err(_) => return None,
        };
        let mut buf: Vec<u8> = Vec::new();
        resp.into_reader().read_to_end(&mut buf).ok()?;
        if buf.is_empty() {
            None
        } else {
            Some(buf)
        }
    }
    fn post_json(&mut self, path_q: &str, body: serde_json::Value) -> Option<serde_json::Value> {
        if self.at.is_empty() {
            let _ = self.mint();
        }
        let url = format!("{HA}{path_q}");
        let send = |at: &str| {
            ureq::post(&url)
                .timeout(Duration::from_secs(8))
                .set("Authorization", &format!("Bearer {at}"))
                .send_json(body.clone())
        };
        let resp = match send(&self.at) {
            Ok(r) => r,
            Err(ureq::Error::Status(401, _)) => {
                let _ = self.mint();
                match send(&self.at) {
                    Ok(r) => r,
                    Err(_) => return None,
                }
            }
            Err(_) => return None,
        };
        resp.into_json().ok()
    }
    fn post_text(&mut self, path_q: &str, body: serde_json::Value) -> Option<String> {
        if self.at.is_empty() {
            let _ = self.mint();
        }
        let url = format!("{HA}{path_q}");
        let send = |at: &str| {
            ureq::post(&url)
                .timeout(Duration::from_secs(8))
                .set("Authorization", &format!("Bearer {at}"))
                .send_json(body.clone())
        };
        let resp = match send(&self.at) {
            Ok(r) => r,
            Err(ureq::Error::Status(401, _)) => {
                let _ = self.mint();
                match send(&self.at) {
                    Ok(r) => r,
                    Err(_) => return None,
                }
            }
            Err(_) => return None,
        };
        resp.into_string().ok()
    }
    /// 用 HA /api/template 拿 entity_id -> area / device_id / device_name 映射；失败返回空 map。
    fn areas(&mut self) -> HashMap<String, EntityMeta> {
        let tpl = "{% for s in states %}{% set dn = device_attr(s.entity_id,'name_by_user') or device_attr(s.entity_id,'name') %}{% set ns = namespace(mac='') %}{% for c in device_attr(s.entity_id,'connections') or [] %}{% if c[0] == 'mac' %}{% set ns.mac = c[1] %}{% endif %}{% endfor %}{{ s.entity_id }}\t{{ area_name(s.entity_id) or '' }}\t{{ device_id(s.entity_id) or '' }}\t{{ dn or '' }}\t{{ ns.mac }}\n{% endfor %}";
        let body = serde_json::json!({ "template": tpl });
        let mut map = HashMap::new();
        if let Some(txt) = self.post_text("/api/template", body) {
            for line in txt.lines() {
                let mut parts = line.splitn(5, '\t');
                let eid = parts.next().unwrap_or("").trim().to_string();
                if eid.is_empty() {
                    continue;
                }
                let area = parts.next().unwrap_or("").trim().to_string();
                let device_id = parts.next().unwrap_or("").trim().to_string();
                let device_name = parts.next().unwrap_or("").trim().to_string();
                let mac = parts.next().unwrap_or("").trim().to_string();
                map.insert(eid, EntityMeta { area, device_id, device_name, mac });
            }
        }
        map
    }
}

type Mapping = Vec<(String, String, String, bool)>;

#[derive(Clone, Default)]
struct EntityMeta {
    area: String,
    device_id: String,
    device_name: String,
    mac: String,
}

fn load_set(path: &str) -> HashSet<String> {
    let mut s = HashSet::new();
    if let Ok(t) = std::fs::read_to_string(path) {
        for line in t.lines() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                s.insert(line.to_string());
            }
        }
    }
    s
}

fn build_devs(
    states: &[serde_json::Value],
    metas: &HashMap<String, EntityMeta>,
    favs: &HashSet<String>,
    hidden: &HashSet<String>,
) -> (Vec<DevRow>, Mapping, f32) {
    struct Item {
        group: String,
        fav: bool,
        order: u8,
        kind: String,
        name: String,
        st: String,
        on: bool,
        min: f32,
        max: f32,
        val: f32,
        icon: String,
        l1: String,
        l2: String,
        l3: String,
        map: (String, String, String, bool),
    }
    #[derive(Clone)]
    struct Raw {
        eid: String,
        dom: String,
        dc: String,
        device_id: String,
        device_name: String,
        mac: String,
        features: u64,
        attr_count: usize,
        group: String,
        fav: bool,
        order: u8,
        kind: String,
        name: String,
        st: String,
        on: bool,
        min: f32,
        max: f32,
        val: f32,
        icon: String,
        l1: String,
        l2: String,
        l3: String,
        map_kind: String,
    }

    fn is_control(dom: &str) -> bool {
        matches!(
            dom,
            "climate" | "light" | "media_player" | "fan" | "cover" | "humidifier" | "switch"
                | "input_boolean"
        )
    }
    // 主控域优先级：高档位优先；同档出现多个控制实体视为多键/多路设备
    fn ctrl_prio(dom: &str) -> u8 {
        match dom {
            "climate" => 1,
            "media_player" => 2,
            "fan" => 3,
            "cover" => 4,
            "humidifier" => 5,
            "light" => 6,
            "switch" => 7,
            _ => 8,
        }
    }
    fn dclabel(dc: &str) -> &'static str {
        match dc {
            "power" => "功率",
            "energy" => "能耗",
            "current" => "电流",
            "voltage" => "电压",
            "battery" => "电量",
            "temperature" => "温度",
            "humidity" => "湿度",
            "pm25" => "PM2.5",
            "filter" => "滤芯",
            "air_quality" => "空气",
            "carbon_dioxide" => "CO2",
            "illuminance" => "光照",
            _ => "读数",
        }
    }

    // 空气净化器的滤芯寿命/空气质量没有 device_class，按同设备并入主卡
    let mut purifier_devs: HashSet<String> = HashSet::new();
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        let dom = eid.split('.').next().unwrap_or("");
        let nm = e["attributes"]["friendly_name"].as_str().unwrap_or("");
        if dom == "fan" && (eid.contains("air_purifier") || nm.contains("净化")) {
            if let Some(m) = metas.get(eid) {
                if !m.device_id.is_empty() {
                    purifier_devs.insert(m.device_id.clone());
                }
            }
        }
    }

    let mut raws: Vec<Raw> = Vec::new();
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        let dom = eid.split('.').next().unwrap_or("");
        let state = e["state"].as_str().unwrap_or("");
        // 离线/未知实体不进设备页；kiosk_hidden 里的实体也不显示
        if matches!(state, "unavailable" | "unknown") || hidden.contains(eid) {
            continue;
        }
        let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
        let meta = metas.get(eid);
        let group = meta
            .map(|m| m.area.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("其他")
            .to_string();
        let device_id = meta.map(|m| m.device_id.clone()).unwrap_or_default();
        let device_name = meta.map(|m| m.device_name.clone()).unwrap_or_default();
        let mac = meta.map(|m| m.mac.clone()).unwrap_or_default();
        let features = e["attributes"]["supported_features"].as_u64().unwrap_or(0);
        let attr_count = e["attributes"]
            .as_object()
            .map(|o| o.len())
            .unwrap_or(0);
        let fav = favs.contains(eid);
        let mut dc_eff = String::new();
        let (kind, order, on, st, min, max, val, icon, l1, l2, l3, map_kind): (
            &str, u8, bool, String, f32, f32, f32, String, String, String, String, &str
        ) = if dom == "climate" {
            let on = !matches!(state, "off" | "unavailable" | "unknown");
            let cur = e["attributes"]["current_temperature"].as_f64();
            let tgt = e["attributes"]["temperature"].as_f64().unwrap_or(24.0);
            let cur_txt = match cur {
                Some(c) => format!("现 {:.0}°", c),
                None => "现 --°".to_string(),
            };
            ("c", 0, on, format!("{:.0}°", tgt), 16.0, 30.0, tgt as f32, "◉".to_string(),
             cur_txt, String::new(), String::new(), "c")
        } else if dom == "light" {
            let on = state == "on";
            let b = e["attributes"]["brightness"].as_f64().unwrap_or(255.0);
            let pct = (b / 255.0 * 100.0).clamp(0.0, 100.0) as f32;
            ("l", 1, on, String::new(), 0.0, 100.0, pct, "☼".to_string(),
             String::new(), String::new(), String::new(), "l")
        } else if dom == "media_player" {
            let on = state == "playing";
            let state_txt = match state {
                "playing" => "播放中", "paused" => "已暂停", "idle" => "空闲",
                "on" => "已开启", "off" => "已关闭", _ => state,
            };
            let title = e["attributes"]["media_title"].as_str().unwrap_or("未在播放").to_string();
            let artist = e["attributes"]["media_artist"].as_str().unwrap_or("").to_string();
            let vol = e["attributes"]["volume_level"].as_f64();
            let (vol_txt, vol_pct) = match vol {
                Some(v) => (format!("音量 {:.0}%", v * 100.0), (v * 100.0) as f32),
                None => ("音量 --".to_string(), 0.0),
            };
            ("mp", 3, on, state_txt.to_string(), 0.0, 100.0, vol_pct, "♪".to_string(),
             title, artist, vol_txt, "mp")
        } else if dom == "fan" && (eid.contains("air_purifier") || name.contains("净化")) {
            let on = state == "on";
            let mode = if let Some(p) = e["attributes"]["preset_mode"].as_str() {
                format!("模式 {}", p)
            } else if let Some(p) = e["attributes"]["percentage"].as_f64() {
                format!("风速 {:.0}%", p)
            } else if on {
                "运行中".to_string()
            } else {
                "已关闭".to_string()
            };
            let pct = e["attributes"]["percentage"].as_f64().map(|p| p as f32).unwrap_or(0.0);
            ("ap", 2, on, mode, 0.0, 100.0, pct, "⚙".to_string(),
             String::new(), String::new(), String::new(), "ap")
        } else if TOGGLE_DOMAINS.contains(&dom) {
            let on = matches!(state, "on" | "open" | "playing");
            let icon = match dom {
                "fan" => "⚙",
                "cover" => "⌂",
                "media_player" => "♪",
                "humidifier" => "◌",
                _ => "◉",
            };
            ("t", 4, on, String::new(), 0.0, 0.0, 0.0, icon.to_string(),
             String::new(), String::new(), String::new(), "t")
        } else if dom == "sensor" {
            let dc0 = e["attributes"]["device_class"].as_str().unwrap_or("");
            let extra = purifier_devs.contains(&device_id)
                && (eid.contains("filter") || eid.contains("air_quality") || eid.contains("pm25"));
            if !SENSOR_CLASSES.contains(&dc0) && !extra {
                continue;
            }
            let mut dc = dc0.to_string();
            if dc.is_empty() {
                if eid.contains("pm25") {
                    dc = "pm25".to_string();
                } else if eid.contains("filter") {
                    dc = "filter".to_string();
                } else if eid.contains("air_quality") {
                    dc = "air_quality".to_string();
                }
            }
            dc_eff = dc.clone();
            let unit = e["attributes"]["unit_of_measurement"].as_str().unwrap_or("");
            let st_txt = format!("{}{}", state, unit);
            if dc == "temperature" {
                let num = state.parse::<f32>().unwrap_or(0.0);
                ("th", 5, false, st_txt, 0.0, 40.0, num, String::new(),
                 String::new(), String::new(), String::new(), "s")
            } else if dc == "humidity" {
                let num = state.parse::<f32>().unwrap_or(0.0);
                ("hu", 5, false, st_txt, 0.0, 100.0, num, "◌".to_string(),
                 String::new(), String::new(), String::new(), "s")
            } else {
                let icon = match dc.as_str() {
                    "pm25" => "⚙",
                    "illuminance" => "☼",
                    "battery" => "◉",
                    _ => "◌",
                };
                ("s", 5, false, st_txt, 0.0, 0.0, 0.0, icon.to_string(),
                 String::new(), String::new(), String::new(), "s")
            }
        } else {
            continue;
        };
        raws.push(Raw {
            eid: eid.to_string(),
            dom: dom.to_string(),
            dc: dc_eff,
            device_id,
            device_name,
            mac,
            features,
            attr_count,
            group,
            fav,
            order,
            kind: kind.to_string(),
            name,
            st,
            on,
            min,
            max,
            val,
            icon,
            l1,
            l2,
            l3,
            map_kind: map_kind.to_string(),
        });
    }

    fn to_item(r: &Raw) -> Item {
        Item {
            group: r.group.clone(),
            fav: r.fav,
            order: r.order,
            kind: r.kind.clone(),
            name: r.name.clone(),
            st: r.st.clone(),
            on: r.on,
            min: r.min,
            max: r.max,
            val: r.val,
            icon: r.icon.clone(),
            l1: r.l1.clone(),
            l2: r.l2.clone(),
            l3: r.l3.clone(),
            map: (r.eid.clone(), r.dom.clone(), r.map_kind.clone(), r.on),
        }
    }

    // 净化器主卡：同设备传感器填到 PM2.5 / 滤芯 / 温湿度(或空气)
    fn fill_purifier(it: &mut Item, sensors: &[Raw]) {
        let mut pm = String::new();
        let mut filt = String::new();
        let mut temp = String::new();
        let mut hum = String::new();
        let mut aq = String::new();
        for s in sensors {
            if pm.is_empty() && (s.dc == "pm25" || s.eid.contains("pm25")) {
                pm = s.st.clone();
            } else if filt.is_empty() && s.eid.contains("filter_life") {
                filt = s.st.clone();
            } else if filt.is_empty() && s.eid.contains("filter") {
                filt = s.st.clone();
            } else if temp.is_empty() && s.dc == "temperature" {
                temp = s.st.clone();
            } else if hum.is_empty() && s.dc == "humidity" {
                hum = s.st.clone();
            } else if aq.is_empty() && s.eid.contains("air_quality") {
                aq = s.st.clone();
            }
        }
        it.l1 = format!("PM2.5 {}", if pm.is_empty() { "--" } else { &pm });
        it.l2 = format!("滤芯 {}", if filt.is_empty() { "--" } else { &filt });
        let th = match (temp.is_empty(), hum.is_empty()) {
            (false, false) => format!("{} · {}", temp, hum),
            (false, true) => temp,
            (true, false) => hum,
            (true, true) => String::new(),
        };
        it.l3 = if !th.is_empty() {
            format!("温湿度 {}", th)
        } else if !aq.is_empty() {
            format!("空气 {}", aq)
        } else {
            "温湿度 --".to_string()
        };
    }

    // 开关类主卡：同设备读数拼成一行（功率 / 电流 / 电压 等）
    fn fill_control_sub(it: &mut Item, sensors: &[Raw]) {
        const ORDER: &[&str] = &[
            "power", "energy", "current", "voltage", "temperature", "humidity", "pm25",
            "carbon_dioxide", "illuminance", "battery",
        ];
        let mut parts: Vec<String> = Vec::new();
        for dc in ORDER {
            for s in sensors.iter().filter(|s| s.dc == *dc) {
                parts.push(format!("{} {}", dclabel(dc), s.st));
            }
        }
        for s in sensors {
            if !ORDER.contains(&s.dc.as_str()) {
                parts.push(if s.dc.is_empty() {
                    s.st.clone()
                } else {
                    format!("{} {}", dclabel(&s.dc), s.st)
                });
            }
        }
        it.l1 = parts.into_iter().take(4).collect::<Vec<_>>().join(" · ");
    }

    // 无控制实体的设备：把同设备读数合成一张信息卡
    fn sensor_item(sensors: Vec<Raw>) -> Option<Item> {
        if sensors.is_empty() {
            return None;
        }
        let dev_name = sensors
            .iter()
            .find(|s| !s.device_name.is_empty())
            .map(|s| s.device_name.clone());
        if let Some(t) = sensors.iter().find(|s| s.dc == "temperature") {
            let mut it = to_item(t);
            if let Some(dn) = dev_name {
                it.name = dn;
            }
            let mut subs: Vec<String> = Vec::new();
            if let Some(h) = sensors.iter().find(|s| s.dc == "humidity") {
                subs.push(format!("湿度 {}", h.st));
            }
            for b in sensors.iter().filter(|s| s.dc == "battery") {
                subs.push(format!("电量 {}", b.st));
            }
            it.l1 = subs.join(" · ");
            it.kind = "th".to_string();
            return Some(it);
        }
        if let Some(h) = sensors.iter().find(|s| s.dc == "humidity") {
            let mut it = to_item(h);
            if let Some(dn) = dev_name {
                it.name = dn;
            }
            it.kind = "hu".to_string();
            return Some(it);
        }
        let prio = |dc: &str| -> u8 {
            match dc {
                "pm25" => 1,
                "carbon_dioxide" => 2,
                "power" => 3,
                "energy" => 4,
                "current" => 5,
                "voltage" => 6,
                "illuminance" => 7,
                "battery" => 8,
                _ => 9,
            }
        };
        let main = sensors.iter().min_by_key(|s| prio(&s.dc))?;
        let mut it = to_item(main);
        if let Some(dn) = dev_name {
            it.name = dn;
        }
        let mut subs: Vec<String> = Vec::new();
        for s in sensors.iter() {
            if s.eid == main.eid {
                continue;
            }
            subs.push(if s.dc.is_empty() {
                s.st.clone()
            } else {
                format!("{} {}", dclabel(&s.dc), s.st)
            });
        }
        it.l1 = subs.join(" · ");
        Some(it)
    }

    let mut items: Vec<Item> = Vec::new();
    let mut by_dev: HashMap<String, Vec<Raw>> = HashMap::new();
    let mut solo: Vec<Raw> = Vec::new();
    for r in raws {
        if !r.mac.is_empty() {
            by_dev.entry(format!("mac:{}", r.mac)).or_default().push(r);
        } else if !r.device_id.is_empty() {
            by_dev.entry(format!("dev:{}", r.device_id)).or_default().push(r);
        } else {
            solo.push(r);
        }
    }
    for r in &solo {
        items.push(to_item(r));
    }
    for (_key, group) in by_dev {
        let mut controls: Vec<Raw> = Vec::new();
        let mut sensors: Vec<Raw> = Vec::new();
        for r in group {
            if is_control(&r.dom) {
                controls.push(r);
            } else if r.dom == "sensor" {
                sensors.push(r);
            }
        }
        // 同一物理设备（MAC 相同）被多个集成重复建成 device 时（如 MIoT + DLNA 小爱音箱），
        // 按实体域折叠重复的控制实体，保留能力/属性最丰富的那个 device
        if !controls.is_empty() {
            let mut by_dom: HashMap<String, Vec<Raw>> = HashMap::new();
            for c in controls.drain(..) {
                by_dom.entry(c.dom.clone()).or_default().push(c);
            }
            for (_dom, list) in by_dom {
                let mut by_did: HashMap<String, Vec<Raw>> = HashMap::new();
                for c in list {
                    by_did.entry(c.device_id.clone()).or_default().push(c);
                }
                if by_did.len() <= 1 {
                    for (_k, v) in by_did {
                        controls.extend(v);
                    }
                } else {
                    let best = by_did
                        .iter()
                        .max_by_key(|(_k, v)| {
                            let f = v.iter().map(|c| c.features).max().unwrap_or(0);
                            let a = v.iter().map(|c| c.attr_count).max().unwrap_or(0);
                            (f, a)
                        })
                        .map(|(k, _)| k.clone());
                    if let Some(k) = best {
                        if let Some(v) = by_did.remove(&k) {
                            controls.extend(v);
                        }
                    }
                }
            }
        }
        if controls.is_empty() {
            if let Some(it) = sensor_item(sensors) {
                items.push(it);
            }
            continue;
        }
        let top_prio = controls.iter().map(|c| ctrl_prio(&c.dom)).min().unwrap();
        let top_count = controls
            .iter()
            .filter(|c| ctrl_prio(&c.dom) == top_prio)
            .count();
        if top_count == 1 {
            let pidx = controls
                .iter()
                .position(|c| ctrl_prio(&c.dom) == top_prio)
                .unwrap();
            let primary = controls[pidx].clone();
            let mut main = to_item(&primary);
            if !primary.device_name.is_empty() {
                main.name = primary.device_name.clone();
            }
            let mut absorbed = false;
            if primary.kind == "ap" {
                fill_purifier(&mut main, &sensors);
                absorbed = true;
            } else if primary.kind == "t" {
                fill_control_sub(&mut main, &sensors);
                absorbed = true;
            }
            items.push(main);
            if !absorbed {
                if let Some(it) = sensor_item(sensors) {
                    items.push(it);
                }
            }
            for (i, c) in controls.iter().enumerate() {
                if i == pidx {
                    continue;
                }
                // 同一设备上被主控覆盖的辅助开关（电源/童锁/sleep mode 等）不再单独出卡
                if c.dom == "switch" {
                    continue;
                }
                items.push(to_item(c));
            }
        } else {
            // 多键/多路设备：每个控制实体单独出卡，不合并
            for c in controls.iter() {
                items.push(to_item(c));
            }
            if let Some(it) = sensor_item(sensors) {
                items.push(it);
            }
        }
    }

    items.sort_by(|a, b| {
        a.group
            .cmp(&b.group)
            .then_with(|| a.fav.cmp(&b.fav).reverse())
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut rows: Vec<DevRow> = Vec::new();
    let mut map: Vec<(String, String, String, bool)> = Vec::new();
    let tile = 290.0f32;
    let gap = 14.0f32;
    let cols = 4usize;
    let mut cursor = 0.0f32;
    let mut i = 0usize;
    while i < items.len() {
        let group = items[i].group.clone();
        let mut j = i;
        while j < items.len() && items[j].group == group {
            j += 1;
        }
        rows.push(DevRow {
            idx: rows.len() as i32,
            name: group.as_str().into(),
            st: "".into(),
            on: false,
            kind: "h".into(),
            min: 0.0,
            max: 0.0,
            val: 0.0,
            x: 0.0,
            y: cursor,
            icon: "".into(),
            l1: "".into(),
            l2: "".into(),
            l3: "".into(),
        });
        map.push((String::new(), String::new(), String::new(), false));
        cursor += 44.0;
        let count = j - i;
        for (k, it) in items[i..j].iter().enumerate() {
            let col = k % cols;
            let r = k / cols;
            let idx = rows.len() as i32;
            rows.push(DevRow {
                idx,
                name: it.name.as_str().into(),
                st: it.st.as_str().into(),
                on: it.on,
                kind: it.kind.as_str().into(),
                min: it.min,
                max: it.max,
                val: it.val,
                x: col as f32 * (tile + gap),
                y: cursor + r as f32 * (tile + gap),
                icon: it.icon.as_str().into(),
                l1: it.l1.as_str().into(),
                l2: it.l2.as_str().into(),
                l3: it.l3.as_str().into(),
            });
            map.push(it.map.clone());
        }
        cursor += ((count + cols - 1) / cols) as f32 * (tile + gap) + 16.0;
        i = j;
    }
    (rows, map, cursor)
}

fn dev_sig(rows: &[DevRow]) -> String {
    let mut s = String::new();
    for r in rows {
        s.push_str(&format!(
            "{}|{}|{}|{}|{}|{:.2}|{:.2}|{:.2}|{:.1}|{:.1}|{}|{}|{}|{}\n",
            r.idx, r.name.as_str(), r.st.as_str(), r.on, r.kind.as_str(),
            r.min, r.max, r.val, r.x, r.y, r.icon.as_str(),
            r.l1.as_str(), r.l2.as_str(), r.l3.as_str(),
        ));
    }
    s
}

fn update_clock(ui: &Dashboard) {
    let now = Local::now();
    ui.set_hhmm(format!("{:02}:{:02}", now.hour(), now.minute()).as_str().into());
    ui.set_ss(format!("{:02}", now.second()).as_str().into());
    ui.set_date_text(
        format!(
            "{}年{}月{}日  {}",
            now.year(),
            now.month(),
            now.day(),
            weekday_cn(now.weekday().num_days_from_monday())
        )
        .as_str()
        .into(),
    );
    ui.set_week(ModelRc::new(VecModel::from(build_week(&now))));
    ui.set_lunar_text(lunar::describe(now.year(), now.month(), now.day()).as_str().into());
}
fn build_week(now: &chrono::DateTime<Local>) -> Vec<DayRow> {
    use chrono::{Datelike, Duration as CD};
    let today = now.date_naive();
    let start = today - CD::days(now.weekday().num_days_from_monday() as i64);
    let mut rows = Vec::new();
    for i in 0..7 {
        let d = start + CD::days(i as i64);
        rows.push(DayRow {
            label: weekday_cn(i).into(),
            num: format!("{}月{}日", d.month(), d.day()).as_str().into(),
            today: d == today,
        });
    }
    rows
}
fn apply_weather(ui: &Dashboard, s: &Snapshot) {
    ui.set_temp(s.temp.as_str().into());
    ui.set_cond(s.cond.as_str().into());
    ui.set_m1(s.m1.as_str().into());
    ui.set_m2(s.m2.as_str().into());
    ui.set_aqi(s.aqi.as_str().into());
    ui.set_hourly_text(s.hourly_text.as_str().into());
    ui.set_fcast(ModelRc::new(VecModel::from(s.fcast.clone())));
}

fn lerp_u8(a: u8, b: u8, t: f64) -> u8 {
    (a as f64 + (b as f64 - a as f64) * t).clamp(0.0, 255.0) as u8
}
fn bg_for_hour(h: f64, sunrise: f64, sunset: f64) -> slint::Color {
    // night -> day 渐变，日出/日落前后各 1 小时过渡
    let day = (16u8, 22u8, 40u8);
    let night = (5u8, 7u8, 16u8);
    let t = if h >= sunrise + 1.0 && h <= sunset - 1.0 {
        1.0
    } else if h > sunrise - 1.0 && h < sunrise + 1.0 {
        ((h - (sunrise - 1.0)) / 2.0).clamp(0.0, 1.0)
    } else if h > sunset - 1.0 && h < sunset + 1.0 {
        1.0 - ((h - (sunset - 1.0)) / 2.0).clamp(0.0, 1.0)
    } else {
        0.0
    };
    slint::Color::from_rgb_u8(
        lerp_u8(night.0, day.0, t),
        lerp_u8(night.1, day.1, t),
        lerp_u8(night.2, day.2, t),
    )
}

// ---------------- 资源（Beszel 协议：自写 solagent / beszel 官方） ----------------
fn load_hosts() -> Vec<(String, String)> {
    let mut v = Vec::new();
    if let Ok(t) = std::fs::read_to_string(hosts_file()) {
        for line in t.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((n, u)) = line.split_once('|') {
                v.push((n.trim().to_string(), u.trim().to_string()));
            }
        }
    }
    if v.is_empty() {
        v.push(("fnOS本机".to_string(), "http://127.0.0.1:61210".to_string()));
    }
    v
}

fn fmt_rate(bytes_per_s: f64) -> String {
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

fn offline_row(name: &str) -> ResRow {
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
        detail: "离线".into(),
        online: false,
        hot: false,
    }
}

// hosts 行 URL 的数据源（Glances 支持已移除，2026-12-18）：
//   http(s)://...          → 自写 solagent（GET / 即回 beszel info JSON）
//   beszel+http://...      → 同上（旧写法，兼容存量行）
//   beszel+ssh://host:port → beszel 官方 agent（ssh 直拉 legacy JSON）
#[derive(Debug)]
enum HostKind { BeszelHttp, BeszelSsh }

fn host_kind(url: &str) -> (HostKind, &str) {
    if let Some(addr) = url.strip_prefix("beszel+ssh://") {
        return (HostKind::BeszelSsh, addr);
    }
    if let Some(rest) = url.strip_prefix("beszel+") {
        return (HostKind::BeszelHttp, rest);
    }
    (HostKind::BeszelHttp, url)
}

fn ssh_addr(addr: &str) -> Option<(&str, &str)> {
    let (h, p) = addr.rsplit_once(':')?;
    if h.is_empty() || p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((h, p))
}

fn beszel_key_file() -> String {
    env_path(
        "SOLUNE_BESZEL_KEY",
        &format!("{}/.config/beszel_agent_key", home_dir()),
    )
}

/// ssh 直拉 beszel 官方 agent（legacy 分支：非 beszel 版本串客户端 → 一次性 JSON）
fn fetch_beszel_ssh(addr: &str) -> Option<serde_json::Value> {
    let (host, port) = ssh_addr(addr)?;
    let key = beszel_key_file();
    let out = std::process::Command::new("ssh")
        .arg("-i").arg(&key)
        .arg("-p").arg(port)
        .args([
            "-o", "BatchMode=yes",
            "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=4",
        ])
        .arg(format!("solune@{}", host))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

// beszel 电池充电状态枚举（源码 internal/hub/mcp/tools.go batteryStateNames）
const BAT_STATE: [&str; 6] = ["未知", "空", "已充满", "充电中", "放电中", "待机"];

/// 解析 Beszel CombinedData 子集（info.*）→ ResRow。
/// 字段全部防御性可选：缺失/坏值按 0/空处理，只要 JSON 可解析即 online。
fn parse_beszel(name: &str, v: &serde_json::Value) -> ResRow {
    let info = &v["info"];
    let cpu = info["cpu"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0) as f32;
    let mem = info["mp"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0) as f32;
    let disk = info["dp"].as_f64().unwrap_or(0.0).clamp(0.0, 100.0) as f32;
    let load1 = info["la"].get(0).and_then(|x| x.as_f64()).unwrap_or(0.0);
    // bb = 全网卡速率和 B/s（beszel BandwidthBytes 语义）
    let net_t = fmt_rate(info["bb"].as_f64().unwrap_or(0.0).max(0.0));
    // dt = 代表温度；超出合理范围丢弃
    let dt = info["dt"].as_f64().filter(|t| (0.0..=150.0).contains(t));
    let temp_t = dt.map(|t| format!("{:.0}\u{00b0}C", t)).unwrap_or_default();
    let gpu_t = info["g"]
        .as_f64()
        .filter(|g| *g > 0.0)
        .map(|g| format!("GPU{:.0}%", g))
        .unwrap_or_default();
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
    let detail = format!("负载{:.2}  {}  {}", load1, temp_t, batt_s).trim().to_string();
    let hot = cpu > 90.0 || mem > 90.0 || disk > 90.0 || dt.map(|t| t > 80.0).unwrap_or(false);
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
        online: true,
        hot,
    }
}

fn build_res(name: &str, url: &str) -> ResRow {
    let (kind, rest) = host_kind(url);
    match kind {
        HostKind::BeszelHttp => {
            let got = ureq::get(rest)
                .timeout(Duration::from_secs(4))
                .call()
                .ok()
                .and_then(|resp| resp.into_json().ok());
            match got {
                Some(v) => parse_beszel(name, &v),
                None => offline_row(name),
            }
        }
        HostKind::BeszelSsh => match fetch_beszel_ssh(rest) {
            Some(v) => parse_beszel(name, &v),
            None => offline_row(name),
        },
    }
}

fn push_row(
    rows: &mut Vec<ActRow>,
    map: &mut Vec<(String, String, String)>,
    label: String,
    sub: String,
    act: bool,
    action: (String, String, String),
    kind: &str,
) {
    let idx = rows.len() as i32;
    rows.push(ActRow {
        idx,
        label: label.as_str().into(),
        sub: sub.as_str().into(),
        act,
        kind: kind.into(),
    });
    map.push(action);
}

fn load_quickacts() -> Vec<(String, String, String, String)> {
    let mut v = Vec::new();
    if let Ok(t) = std::fs::read_to_string(quickacts_file()) {
        for line in t.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('|').map(|s| s.trim()).collect();
            if parts.len() == 4 {
                v.push((
                    parts[0].to_string(),
                    parts[1].to_string(),
                    parts[2].to_string(),
                    parts[3].to_string(),
                ));
            }
        }
    }
    v
}

/// 基础生活条目（不含待办明细与日历）。返回 (rows, map, todo_entities)
fn build_acts(
    states: &[serde_json::Value],
    quick: &[(String, String, String, String)],
) -> (
    Vec<ActRow>,
    Vec<(String, String, String)>,
    Vec<(String, String)>,
) {
    let mut rows: Vec<ActRow> = Vec::new();
    let mut map: Vec<(String, String, String)> = Vec::new();
    let none = || ("".to_string(), "".to_string(), "".to_string());
    // 一键（回家/离家/全关），来自本地配置
    for (label, dom, svc, eid) in quick {
        push_row(&mut rows, &mut map, label.clone(), "一键".into(), true, (dom.clone(), svc.clone(), eid.clone()), "quick");
    }
    // 场景
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "scene" {
            continue;
        }
        let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
        push_row(&mut rows, &mut map, name, "场景".into(), true, ("scene".into(), "turn_on".into(), eid.to_string()), "scene");
    }
    // 脚本
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "script" {
            continue;
        }
        let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
        push_row(&mut rows, &mut map, name, "脚本".into(), true, ("script".into(), "turn_on".into(), eid.to_string()), "script");
    }
    // 媒体
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "media_player" {
            continue;
        }
        let state = e["state"].as_str().unwrap_or("");
        let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid);
        let title = e["attributes"]["media_title"].as_str().unwrap_or("");
        let label = if title.is_empty() {
            name.to_string()
        } else {
            format!("{} · {}", name, title)
        };
        let sub = match state {
            "playing" => "播放中".to_string(),
            "paused" => "暂停".to_string(),
            "idle" => "空闲".to_string(),
            "off" => "关闭".to_string(),
            _ => state.to_string(),
        };
        push_row(&mut rows, &mut map, label, sub, true, ("media_player".into(), "media_play_pause".into(), eid.to_string()), "media");
    }
    // 待办实体（明细稍后由线程补齐）
    let mut todo_entities: Vec<(String, String)> = Vec::new();
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "todo" {
            continue;
        }
        let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
        todo_entities.push((name, eid.to_string()));
    }
    // 在家
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "person" {
            continue;
        }
        let state = e["state"].as_str().unwrap_or("");
        let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
        let sub = match state {
            "home" => "在家".to_string(),
            "not_home" => "离家".to_string(),
            _ => state.to_string(),
        };
        push_row(&mut rows, &mut map, name, sub, false, none(), "person");
    }
    // 通知
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "persistent_notification" {
            continue;
        }
        let name = e["attributes"]["title"]
            .as_str()
            .or(e["attributes"]["message"].as_str())
            .unwrap_or("通知")
            .to_string();
        push_row(&mut rows, &mut map, name, "通知".into(), false, none(), "notif");
    }
    (rows, map, todo_entities)
}

fn fmt_start(s: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return dt.format("%m/%d %H:%M").to_string();
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return d.format("%m/%d").to_string();
    }
    s.to_string()
}

fn calendar_items(client: &mut HaClient, states: &[serde_json::Value]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let now = chrono::Local::now();
    let start = now.to_rfc3339();
    let end = (now + chrono::Duration::days(7)).to_rfc3339();
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if eid.split('.').next().unwrap_or("") != "calendar" {
            continue;
        }
        let body = serde_json::json!({ "entity_id": eid, "start_date_time": start, "end_date_time": end });
        if let Some(v) = client.post_json("/api/services/calendar/get_events?return_response", body) {
            let arr = v["service_response"][eid]["events"]
                .as_array()
                .cloned()
                .or_else(|| v[eid]["events"].as_array().cloned())
                .unwrap_or_default();
            for ev in arr.iter().take(6) {
                let summary = ev["summary"].as_str().unwrap_or("(未命名事件)").to_string();
                let st = ev["start"].as_str().unwrap_or("");
                out.push((summary, fmt_start(st)));
            }
        }
    }
    out
}

fn mtime(path: &str) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = Dashboard::new()?;
    // 关闭 Slint 的松手惯性滑行：Flickable 的摩擦系数在库里写死（0.015），
    // 一次快滑会一路甩到底，中间位置很难停住。设为 Reduced 后拖动 1:1 跟手、松手即停。
    let _ = i_slint_core::with_existing_context(|ctx| {
        ctx.set_motion_preference(i_slint_core::MotionPreference::Reduced);
    });
    ui.window().set_fullscreen(true);
    if let Ok(p) = std::env::var("SOLUNE_START_PAGE") {
        if let Ok(n) = p.parse::<i32>() {
            ui.set_page(n);
        }
    }
    update_clock(&ui);

    // 运行期配置（fnOS 设置页）：mtime 热读 + 自动轮播（触摸重置计时）
    let cfg_arc: Arc<Mutex<SoluneCfg>> = Arc::new(Mutex::new(load_cfg(&config_file())));
    apply_cfg(&ui, &cfg_arc.lock().unwrap());
    let last_touch: Arc<std::sync::atomic::AtomicI64> =
        Arc::new(std::sync::atomic::AtomicI64::new(Local::now().timestamp()));

    // 日出/日落（供昼夜主题）+ 室外天气（供室内外对照）
    let sun_arc: Arc<Mutex<(f64, f64)>> = Arc::new(Mutex::new((6.0, 18.0)));
    let outdoor_arc: Arc<Mutex<(String, String)>> = Arc::new(Mutex::new((String::new(), String::new())));

    // 时钟 + 昼夜背景 + 配置热读/轮播
    let wk = ui.as_weak();
    let sun_clock = sun_arc.clone();
    let cfg_timer = cfg_arc.clone();
    let touch_timer = last_touch.clone();
    let mut last_cfg_m = mtime(&config_file());
    let mut last_rotate_ts = Local::now().timestamp();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(ui) = wk.upgrade() {
            update_clock(&ui);
            let now = Local::now();
            let h = now.hour() as f64 + now.minute() as f64 / 60.0;
            let (sr, ss) = *sun_clock.lock().unwrap();
            ui.set_bg_color(bg_for_hour(h, sr, ss));

            // 配置热读：解析成功才推进 mtime（坏值/半写不粘滞，下次 mtime 变化再试）
            let m = mtime(&config_file());
            if m != last_cfg_m {
                if let Some(c) = load_cfg_opt(&config_file()) {
                    last_cfg_m = m;
                    apply_cfg(&ui, &c);
                    *cfg_timer.lock().unwrap() = c;
                }
            }
            let c = cfg_timer.lock().unwrap().clone();
            // 当前页被禁用 → 切到首个启用页
            if !c.enabled_pages().contains(&ui.get_page()) {
                ui.set_page(c.next_page(ui.get_page()));
                last_rotate_ts = now.timestamp();
            }
            // 自动轮播：距上次触摸/翻页超过间隔才切
            let ts = now.timestamp();
            let lt = touch_timer.load(std::sync::atomic::Ordering::Relaxed);
            if rotate_due(ts, lt, last_rotate_ts, c.rotate_seconds) {
                ui.set_page(c.next_page(ui.get_page()));
                last_rotate_ts = ts;
            }
        }
    });

    // 天气线程
    let ww = ui.as_weak();
    let sun_w = sun_arc.clone();
    let out_w = outdoor_arc.clone();
    std::thread::spawn(move || {
        let p = provider::OpenMeteo { lat: LAT, lon: LON };
        loop {
            if let Ok(snap) = provider::DataProvider::fetch(&p) {
                *sun_w.lock().unwrap() = (snap.sunrise_h, snap.sunset_h);
                *out_w.lock().unwrap() = (
                    snap.temp.clone(),
                    format!("{:.0}%", snap.humidity),
                );
                let w = ww.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        apply_weather(&ui, &snap);
                    }
                });
            }
            std::thread::sleep(Duration::from_secs(15 * 60));
        }
    });

    // 翻页（触摸重置轮播计时）
    let wd0 = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_open_devices(move || {
        touch_now(&lt);
        if let Some(u) = wd0.upgrade() {
            u.set_page(1);
        }
    });
    let wr0 = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_open_resources(move || {
        touch_now(&lt);
        if let Some(u) = wr0.upgrade() {
            u.set_page(2);
        }
    });
    let wb = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_back_info(move || {
        touch_now(&lt);
        if let Some(u) = wb.upgrade() {
            u.set_page(0);
        }
    });
    let wlife = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_open_life(move || {
        touch_now(&lt);
        if let Some(u) = wlife.upgrade() {
            u.set_page(3);
        }
    });
    let wmon = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_open_monitor(move || {
        touch_now(&lt);
        if let Some(u) = wmon.upgrade() {
            u.set_page(4);
        }
    });

    // HA 客户端 + 设备映射
    let rt = std::fs::read_to_string(token_file()).unwrap_or_default().trim().to_string();
    let client = Arc::new(Mutex::new(HaClient::new(rt)));
    let mapping: Arc<Mutex<Mapping>> = Arc::new(Mutex::new(Vec::new()));

    // 设备 + 告警 + 门铃 轮询
    let wd = ui.as_weak();
    let client_poll = client.clone();
    let mapping_poll = mapping.clone();
    let out_dev = outdoor_arc.clone();
    let cfg_dev = cfg_arc.clone();
    std::thread::spawn(move || {
        let mut last_tok_mtime = mtime(&token_file());
        let mut last_area_ts: i64 = 0;
        let mut areas: HashMap<String, EntityMeta> = HashMap::new();
        let mut last_events: HashMap<String, String> = HashMap::new();
        let mut last_dev_sig: Option<String> = None;
        loop {
            // token 热加载
            let now_m = mtime(&token_file());
            if now_m != last_tok_mtime {
                if let Ok(t) = std::fs::read_to_string(token_file()) {
                    let mut c = client_poll.lock().unwrap();
                    c.rt = t.trim().to_string();
                    c.at.clear();
                }
                last_tok_mtime = now_m;
            }
            // favorites/hidden 每轮重读（设置页保存即生效）
            let favs = load_set(&favorites_file());
            let hidden = load_set(&hidden_file());
            let states = { client_poll.lock().unwrap().states() };
            match states {
                Ok(states) => {
                    // 每 10 分钟刷新一次 area（模板调用较重）
                    let now_ts = Local::now().timestamp();
                    if now_ts - last_area_ts > 600 || areas.is_empty() {
                        areas = client_poll.lock().unwrap().areas();
                        last_area_ts = now_ts;
                    }
                    let (rows, map, dev_page_h) = build_devs(&states, &areas, &favs, &hidden);
                    let cnt = format!("共 {} 个", rows.iter().filter(|r| r.kind != "h").count());
                    *mapping_poll.lock().unwrap() = map;
                    // 只有设备列表真正变化才重建模型：否则每轮刷新都会销毁/重建全部卡片，
                    // 在滑动手势进行中造成卡顿（4 秒一次）。
                    let sig = dev_sig(&rows);
                    let devs_changed = last_dev_sig.as_deref() != Some(sig.as_str());
                    if devs_changed {
                        last_dev_sig = Some(sig);
                    }

                    // 告警
                    let mut alarms: Vec<String> = Vec::new();
                    for e in &states {
                        let eid = e["entity_id"].as_str().unwrap_or("");
                        if eid.split('.').next().unwrap_or("") != "binary_sensor" {
                            continue;
                        }
                        let dc = e["attributes"]["device_class"].as_str().unwrap_or("");
                        let st = e["state"].as_str().unwrap_or("");
                        if ALARM_CLASSES.contains(&dc) && (st == "on" || st == "unsafe") {
                            let nm = e["attributes"]["friendly_name"].as_str().unwrap_or(eid);
                            alarms.push(nm.to_string());
                        }
                    }
                    let alarm_on = !alarms.is_empty();
                    let alarm_text = if alarm_on {
                        format!("⚠ 告警：{}", alarms.join(" / "))
                    } else {
                        String::new()
                    };

                    // 门铃：event 实体状态变化即触发（名称含门铃/doorbell）
                    let mut doorbell = false;
                    for e in &states {
                        let eid = e["entity_id"].as_str().unwrap_or("");
                        if eid.split('.').next().unwrap_or("") != "event" {
                            continue;
                        }
                        let nm = e["attributes"]["friendly_name"].as_str().unwrap_or("").to_lowercase();
                        if !(nm.contains("门铃") || nm.contains("doorbell") || nm.contains("door")) {
                            continue;
                        }
                        let st = e["state"].as_str().unwrap_or("").to_string();
                        let prev = last_events.get(eid).cloned();
                        if prev.is_some() && prev.as_deref() != Some(st.as_str()) {
                            doorbell = true;
                        }
                        last_events.insert(eid.to_string(), st);
                    }

                    // 室内外温湿度
                    let (ot, oh) = out_dev.lock().unwrap().clone();
                    let mut indoor: Option<(String, String)> = None;
                    for e in &states {
                        let eid = e["entity_id"].as_str().unwrap_or("");
                        if eid.split('.').next().unwrap_or("") != "sensor" {
                            continue;
                        }
                        let dc = e["attributes"]["device_class"].as_str().unwrap_or("");
                        if dc == "temperature" && indoor.is_none() {
                            let v = e["state"].as_str().unwrap_or("");
                            indoor = Some((format!("{}{}", v, e["attributes"]["unit_of_measurement"].as_str().unwrap_or("°C")), String::new()));
                        } else if dc == "humidity" {
                            if let Some((_, h)) = indoor.as_mut() {
                                if h.is_empty() {
                                    *h = format!("{}{}", e["state"].as_str().unwrap_or(""), e["attributes"]["unit_of_measurement"].as_str().unwrap_or("%"));
                                }
                            }
                        }
                    }
                    let indoor_text = match indoor {
                        Some((t, h)) => {
                            let mut s = format!("室内 {}{}", t, if h.is_empty() { String::new() } else { format!(" {}", h) });
                            if !ot.is_empty() {
                                s.push_str(&format!("   ·   室外 {}{}", ot, if oh.is_empty() { String::new() } else { format!("/{}", oh) }));
                            }
                            s
                        }
                        None => if !ot.is_empty() { format!("室外 {}{}", ot, if oh.is_empty() { String::new() } else { format!("/{}", oh) }) } else { String::new() },
                    };

                    let status = format!("HA 已连接 · {} 更新", Local::now().format("%H:%M"));
                    let w = wd.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            if devs_changed {
                                ui.set_devs(ModelRc::new(VecModel::from(rows)));
                                ui.set_dev_count_text(cnt.as_str().into());
                                ui.set_dev_page_height(dev_page_h);
                            }
                            ui.set_alarm_on(alarm_on);
                            ui.set_alarm_text(alarm_text.as_str().into());
                            ui.set_indoor_text(indoor_text.as_str().into());
                            ui.set_status_text(status.as_str().into());
                            ui.set_status_bad(false);
                            if doorbell_should_switch(doorbell, ui.get_page_monitor_enabled()) {
                                ui.set_page(4);
                            }
                        }
                    });
                }
                Err(_) => {
                    let w = wd.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_status_text("HA 离线".into());
                            ui.set_status_bad(true);
                        }
                    });
                }
            }
            // 先取值再睡：MutexGuard 不能跨过 sleep 存活（会阻塞事件循环的 cfg 热读）
            let secs = cfg_dev.lock().unwrap().refresh_seconds;
            std::thread::sleep(Duration::from_secs(secs));
        }
    });

    // 资源轮询（含 hosts 热加载）
    let wh = ui.as_weak();
    std::thread::spawn(move || {
        let mut hosts = load_hosts();
        let mut last_m = mtime(&hosts_file());
        loop {
            let now_m = mtime(&hosts_file());
            if now_m != last_m {
                hosts = load_hosts();
                last_m = now_m;
            }
            let rows: Vec<ResRow> = hosts.iter().map(|(n, u)| build_res(n, u)).collect();
            let w = wh.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_resources(ModelRc::new(VecModel::from(rows)));
                }
            });
            std::thread::sleep(Duration::from_secs(5));
        }
    });

    // 生活/快捷 轮询（含待办明细 / 日历 / 留言板）
    let wa = ui.as_weak();
    let client_a = client.clone();
    let map_a: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let todo_map: Arc<Mutex<HashMap<i32, (String, String, bool)>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let map_a_thread = map_a.clone();
    let todo_map_thread = todo_map.clone();
    let quick = load_quickacts();
    let cfg_life = cfg_arc.clone();
    std::thread::spawn(move || {
        loop {
            let states = { client_a.lock().unwrap().states() };
            if let Ok(states) = states {
                let (mut rows, mut map, todo_entities) = build_acts(&states, &quick);
                let mut tmap: HashMap<i32, (String, String, bool)> = HashMap::new();
                {
                    let mut cl = client_a.lock().unwrap();
                    // 待办明细
                    for (_nm, eid) in &todo_entities {
                        let body = serde_json::json!({ "entity_id": eid });
                        if let Some(v) = cl.post_json("/api/services/todo/get_items?return_response", body) {
                            let arr = v["service_response"][eid]["items"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default();
                            for it in arr.iter().take(8) {
                                let summary = it["summary"].as_str().unwrap_or("(未命名)").to_string();
                                let uid = it["uid"].as_str().unwrap_or("").to_string();
                                let done = it["status"].as_str().unwrap_or("") == "completed";
                                let idx = rows.len() as i32;
                                push_row(
                                    &mut rows,
                                    &mut map,
                                    summary,
                                    if done { "✓ 已完成".to_string() } else { "○ 待办".to_string() },
                                    !uid.is_empty(),
                                    ("".into(), "".into(), "".into()),
                                    "todoitem",
                                );
                                tmap.insert(idx, (eid.to_string(), uid, done));
                            }
                        }
                    }
                    // 日历
                    let cal = calendar_items(&mut cl, &states);
                    for (s, t) in &cal {
                        push_row(&mut rows, &mut map, s.clone(), t.clone(), false, ("".into(), "".into(), "".into()), "calendar");
                    }
                    // 今日摘要：最近日程 + 待办项数
                    let today_text = {
                        let mut parts: Vec<String> = Vec::new();
                        if let Some((s, t)) = cal.first() {
                            parts.push(format!("日程 {} {}", s, t));
                        }
                        let todo_cnt = tmap.len();
                        if todo_cnt > 0 {
                            parts.push(format!("待办 {} 项", todo_cnt));
                        }
                        parts.join("   ·   ")
                    };
                    let w = wa.clone();
                    let mt = map_a_thread.clone();
                    let tm = todo_map_thread.clone();
                    let notes = std::fs::read_to_string(notes_file()).unwrap_or_default();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_acts(ModelRc::new(VecModel::from(rows)));
                            ui.set_today_text(today_text.as_str().into());
                            ui.set_notes_text(notes.trim().into());
                        }
                    });
                    *mt.lock().unwrap() = map;
                    *tm.lock().unwrap() = tmap;
                }
            }
            let secs = cfg_life.lock().unwrap().refresh_seconds;
            std::thread::sleep(Duration::from_secs(secs));
        }
    });

    // 快捷动作（场景/脚本/媒体整行点击 = 媒体播放暂停）
    let client_a2 = client.clone();
    let map_a2 = map_a.clone();
    let lt = last_touch.clone();
    ui.on_act2(move |idx: i32| {
        touch_now(&lt);
        let entry = { map_a2.lock().unwrap().get(idx as usize).cloned() };
        if let Some((dom, svc, eid)) = entry {
            if dom.is_empty() {
                return;
            }
            let c = client_a2.clone();
            std::thread::spawn(move || {
                let _ = c.lock().unwrap().call(&dom, &svc, &eid);
            });
        }
    });

    // 媒体额外控制
    let client_med = client.clone();
    let map_med = map_a.clone();
    let lt = last_touch.clone();
    ui.on_media_ctl(move |idx: i32, action: i32| {
        touch_now(&lt);
        let eid = { map_med.lock().unwrap().get(idx as usize).map(|m| m.2.clone()) };
        if let Some(eid) = eid {
            let svc = match action {
                0 => "media_previous_track",
                1 => "media_play_pause",
                2 => "media_next_track",
                3 => "volume_up",
                4 => "volume_down",
                _ => return,
            };
            let c = client_med.clone();
            std::thread::spawn(move || {
                let _ = c.lock().unwrap().call("media_player", svc, &eid);
            });
        }
    });

    // 设备页媒体卡片控制（与生活页共用同一组 HA 服务名）
    let client_dm = client.clone();
    let mapping_dm = mapping.clone();
    let lt = last_touch.clone();
    ui.on_dev_media(move |idx: i32, action: i32| {
        touch_now(&lt);
        let eid = { mapping_dm.lock().unwrap().get(idx as usize).map(|m| m.0.clone()) };
        if let Some(eid) = eid {
            let svc = match action {
                0 => "media_previous_track",
                1 => "media_play_pause",
                2 => "media_next_track",
                3 => "volume_down",
                4 => "volume_up",
                _ => return,
            };
            let c = client_dm.clone();
            std::thread::spawn(move || {
                let _ = c.lock().unwrap().call("media_player", svc, &eid);
            });
        }
    });

    // 待办勾选
    let client_td = client.clone();
    let todo_map_cb = todo_map.clone();
    let lt = last_touch.clone();
    ui.on_todo_toggle(move |idx: i32| {
        touch_now(&lt);
        let entry = { todo_map_cb.lock().unwrap().get(&idx).cloned() };
        if let Some((eid, uid, done)) = entry {
            if uid.is_empty() {
                return;
            }
            let new_status = if done { "needs_action" } else { "completed" };
            let body = serde_json::json!({ "entity_id": eid, "item": uid, "status": new_status });
            let c = client_td.clone();
            std::thread::spawn(move || {
                let _ = c.lock().unwrap().call_data("todo", "update_item", body);
            });
        }
    });

    // 设备滑条（亮度/空调温度）
    let client_lvl = client.clone();
    let mapping_lvl = mapping.clone();
    let lt = last_touch.clone();
    ui.on_set_level(move |idx: i32, val: f32| {
        touch_now(&lt);
        let entry = { mapping_lvl.lock().unwrap().get(idx as usize).cloned() };
        if let Some((eid, dom, kind, _on)) = entry {
            if dom.is_empty() {
                return;
            }
            let body = match kind.as_str() {
                "l" => serde_json::json!({ "entity_id": eid, "brightness_pct": val.round() as i64 }),
                "c" => serde_json::json!({ "entity_id": eid, "temperature": (val * 2.0).round() / 2.0 }),
                _ => return,
            };
            let svc = if kind == "l" { "turn_on" } else { "set_temperature" };
            let dom2 = dom.clone();
            let c = client_lvl.clone();
            std::thread::spawn(move || {
                let _ = c.lock().unwrap().call_data(&dom2, svc, body);
            });
        }
    });

    // 摄像头快照轮询
    let wcam = ui.as_weak();
    let client_cam = client.clone();
    let cam_paths: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cam_paths_thread = cam_paths.clone();
    std::thread::spawn(move || loop {
        let states = { client_cam.lock().unwrap().states() };
        if let Ok(states) = states {
            let cams: Vec<serde_json::Value> = states
                .iter()
                .filter(|e| e["entity_id"].as_str().map_or(false, |s| s.starts_with("camera.")))
                .cloned()
                .collect();
            let mut pairs: Vec<(String, String)> = Vec::new();
            {
                let mut cl = client_cam.lock().unwrap();
                for (i, e) in cams.iter().enumerate() {
                    let eid = e["entity_id"].as_str().unwrap_or("");
                    let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
                    if let Some(bytes) = cl.get_bytes(&format!("{HA}/api/camera_proxy/{eid}")) {
                        let path = format!("/tmp/kiosk_cam_{}.jpg", i);
                        if std::fs::write(&path, &bytes).is_ok() {
                            pairs.push((name, path));
                        }
                    }
                }
            }
            let w = wcam.clone();
            let paths_for_ui = pairs.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    let rows: Vec<CamRow> = paths_for_ui
                        .iter()
                        .enumerate()
                        .filter_map(|(i, (n, p))| {
                            slint::Image::load_from_path(std::path::Path::new(p))
                                .ok()
                                .map(|img| CamRow { idx: i as i32, name: n.as_str().into(), img })
                        })
                        .collect();
                    ui.set_cams(ModelRc::new(VecModel::from(rows)));
                }
            });
            *cam_paths_thread.lock().unwrap() = pairs;
        }
        std::thread::sleep(Duration::from_secs(10));
    });

    // 摄像头全屏
    let wfocus = ui.as_weak();
    let cam_paths_focus = cam_paths.clone();
    let lt = last_touch.clone();
    ui.on_focus_cam(move |idx: i32| {
        touch_now(&lt);
        let pair = { cam_paths_focus.lock().unwrap().get(idx as usize).cloned() };
        if let Some((name, path)) = pair {
            if let Ok(img) = slint::Image::load_from_path(std::path::Path::new(&path)) {
                if let Some(ui) = wfocus.upgrade() {
                    ui.set_focus_img(img);
                    ui.set_focus_name(name.as_str().into());
                    ui.set_focus_on(true);
                }
            }
        }
    });
    let wclose = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_close_cam(move || {
        touch_now(&lt);
        if let Some(ui) = wclose.upgrade() {
            ui.set_focus_on(false);
        }
    });

    // 计时器（倒计时/番茄钟）
    let timer_state: Arc<Mutex<(i64, bool)>> = Arc::new(Mutex::new((0, false))); // (剩余秒, 运行中)
    let wct = ui.as_weak();
    let timer_state_tick = timer_state.clone();
    let cd_timer = Timer::default();
    cd_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let mut s = timer_state_tick.lock().unwrap();
        if s.1 && s.0 > 0 {
            s.0 -= 1;
            if s.0 == 0 {
                s.1 = false;
            }
        }
        let (secs, running) = *s;
        drop(s);
        let text = if secs == 0 && !running {
            String::new()
        } else {
            format!("{:02}:{:02}", secs / 60, secs % 60)
        };
        if let Some(ui) = wct.upgrade() {
            ui.set_countdown_text(text.as_str().into());
            ui.set_timer_running(running);
        }
    });
    let timer_add = timer_state.clone();
    let lt = last_touch.clone();
    ui.on_timer_add(move |mins: i32| {
        touch_now(&lt);
        let mut s = timer_add.lock().unwrap();
        s.0 = (s.0 + mins as i64 * 60).max(0);
    });
    let timer_toggle = timer_state.clone();
    let lt = last_touch.clone();
    ui.on_timer_toggle(move || {
        touch_now(&lt);
        let mut s = timer_toggle.lock().unwrap();
        if s.0 > 0 {
            s.1 = !s.1;
        }
    });

    // 设备行点击（toggle / 开关）
    let client_t = client.clone();
    let mapping_t = mapping.clone();
    let lt = last_touch.clone();
    ui.on_act(move |idx: i32| {
        touch_now(&lt);
        let entry = { mapping_t.lock().unwrap().get(idx as usize).cloned() };
        if let Some((eid, dom, kind, on)) = entry {
            if dom.is_empty() {
                return;
            }
            let c = client_t.clone();
            std::thread::spawn(move || {
                let mut cl = c.lock().unwrap();
                match kind.as_str() {
                    "t" | "l" | "ap" => {
                        let _ = cl.call(&dom, "toggle", &eid);
                    }
                    "c" => {
                        let svc = if on { "turn_off" } else { "turn_on" };
                        let _ = cl.call("climate", svc, &eid);
                    }
                    _ => {}
                }
            });
        }
    });

    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn device_page_filters_offline_and_hidden() {
        let states = vec![
            json!({"entity_id":"light.a","state":"on","attributes":{"friendly_name":"A","brightness":200}}),
            json!({"entity_id":"switch.b","state":"unavailable","attributes":{"friendly_name":"B"}}),
            json!({"entity_id":"switch.c","state":"off","attributes":{"friendly_name":"C"}}),
            json!({"entity_id":"switch.d","state":"off","attributes":{"friendly_name":"D"}}),
            json!({"entity_id":"sensor.e","state":"22.5","attributes":{"friendly_name":"E","device_class":"temperature","unit_of_measurement":"°C"}}),
            json!({"entity_id":"switch.f","state":"unknown","attributes":{"friendly_name":"F"}}),
        ];
        let areas = std::collections::HashMap::new();
        let favs = std::collections::HashSet::new();
        let mut hidden = std::collections::HashSet::new();
        hidden.insert("switch.d".to_string());

        let (_rows, map, _h) = build_devs(&states, &areas, &favs, &hidden);
        let visible: Vec<&str> = map
            .iter()
            .map(|m| m.0.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        // unavailable(b)、hidden(d)、unknown(f) 都被过滤，只剩 a/c/e
        assert_eq!(visible, vec!["light.a", "switch.c", "sensor.e"]);
    }

    fn tmp_cfg(name: &str, content: Option<&str>) -> String {
        let p = std::env::temp_dir().join(format!("solune_cfg_test_{}_{}.json", name, std::process::id()));
        match content {
            Some(c) => std::fs::write(&p, c).unwrap(),
            None => { let _ = std::fs::remove_file(&p); }
        }
        p.to_string_lossy().to_string()
    }

    #[test]
    fn cfg_missing_file_defaults() {
        let p = tmp_cfg("missing", None);
        let c = load_cfg(&p);
        assert!(c.pages.info && c.pages.devices && c.pages.resources && c.pages.life && c.pages.monitor);
        assert_eq!(c.rotate_seconds, 0);
        assert_eq!(c.refresh_seconds, 4);
    }

    #[test]
    fn cfg_broken_json_defaults() {
        let p = tmp_cfg("broken", Some("{not json!!"));
        let c = load_cfg(&p);
        assert!(c.pages.info);
        assert_eq!(c.refresh_seconds, 4);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cfg_all_pages_off_forces_info() {
        let p = tmp_cfg("alloff", Some(r#"{"pages":{"info":false,"devices":false,"resources":false,"life":false,"monitor":false}}"#));
        let c = load_cfg(&p);
        assert!(c.pages.info, "全关时必须兜底保留信息页");
        assert!(!c.pages.devices);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cfg_clamps_ranges() {
        let p = tmp_cfg("clamp", Some(r#"{"rotate_seconds":-5,"refresh_seconds":999}"#));
        let c = load_cfg(&p);
        assert_eq!(c.rotate_seconds, 0);
        assert_eq!(c.refresh_seconds, 30);
        let p2 = tmp_cfg("clamp2", Some(r#"{"rotate_seconds":99999,"refresh_seconds":0}"#));
        let c2 = load_cfg(&p2);
        assert_eq!(c2.rotate_seconds, 3600);
        assert_eq!(c2.refresh_seconds, 2);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn cfg_partial_pages_default_true() {
        let p = tmp_cfg("partial", Some(r#"{"pages":{"resources":false}}"#));
        let c = load_cfg(&p);
        assert!(c.pages.info && c.pages.devices && c.pages.life && c.pages.monitor);
        assert!(!c.pages.resources);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cfg_next_page_cycles_enabled_only() {
        let p = tmp_cfg("cycle", Some(r#"{"pages":{"info":true,"devices":false,"resources":true,"life":false,"monitor":false}}"#));
        let c = load_cfg(&p);
        assert_eq!(c.next_page(0), 2);
        assert_eq!(c.next_page(2), 0);
        // 当前页被禁用时落到首个启用页
        assert_eq!(c.next_page(1), 0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn rotate_due_respects_touch_and_interval() {
        // 未开启轮播
        assert!(!rotate_due(100, 0, 0, 0));
        // 刚触摸过，不轮播
        assert!(!rotate_due(100, 95, 0, 10));
        // 距触摸与上次翻页均超过间隔
        assert!(rotate_due(100, 80, 80, 10));
        // 触摸重置后不轮播
        assert!(!rotate_due(100, 98, 80, 10));
        // 刚翻过页不立刻再翻
        assert!(!rotate_due(100, 0, 98, 10));
    }

    #[test]
    fn doorbell_skips_disabled_monitor_page() {
        // 监控页被禁用时门铃不应跳转（避免跳到空页再被弹回的闪烁）
        assert!(!doorbell_should_switch(true, false));
        assert!(doorbell_should_switch(true, true));
        assert!(!doorbell_should_switch(false, true));
        assert!(!doorbell_should_switch(false, false));
    }

    #[test]
    fn cfg_opt_none_on_broken_json() {
        // 解析失败必须可区分：返回 None 让调用方不推进 mtime，避免坏值粘滞
        let p = tmp_cfg("opt_broken", Some("{oops"));
        assert!(load_cfg_opt(&p).is_none());
        let _ = std::fs::remove_file(&p);
        // 缺失文件同样视为「无有效配置」，不推进 mtime（下次出现即读到）
        let p2 = tmp_cfg("opt_missing", None);
        assert!(load_cfg_opt(&p2).is_none());
    }

    #[test]
    fn device_page_special_tiles() {
        let states = vec![
            json!({"entity_id":"sensor.t","state":"22.5","attributes":{"friendly_name":"客厅温度","device_class":"temperature","unit_of_measurement":"°C"}}),
            json!({"entity_id":"sensor.h","state":"55","attributes":{"friendly_name":"客厅湿度","device_class":"humidity","unit_of_measurement":"%"}}),
            json!({"entity_id":"media_player.s","state":"playing","attributes":{"friendly_name":"小爱","media_title":"晴天","media_artist":"周杰伦","volume_level":0.4}}),
            json!({"entity_id":"fan.sample_air_purifier","state":"on","attributes":{"friendly_name":"净化器","preset_mode":"Auto","percentage":60}}),
            json!({"entity_id":"sensor.sample_pm25_density","state":"12","attributes":{"friendly_name":"PM2.5","device_class":"pm25","unit_of_measurement":"μg/m³"}}),
            json!({"entity_id":"sensor.sample_filter_life_level","state":"80","attributes":{"friendly_name":"滤芯","unit_of_measurement":"%"}}),
            json!({"entity_id":"sensor.sample_indoor_temperature","state":"24.5","attributes":{"friendly_name":"净化器温度","device_class":"temperature","unit_of_measurement":"°C"}}),
            json!({"entity_id":"sensor.sample_relative_humidity","state":"55","attributes":{"friendly_name":"净化器湿度","device_class":"humidity","unit_of_measurement":"%"}}),
        ];
        let mut metas: HashMap<String, EntityMeta> = HashMap::new();
        let mut add = |eid: &str, did: &str| {
            metas.insert(
                eid.to_string(),
                EntityMeta {
                    area: String::new(),
                    device_id: did.to_string(),
                    device_name: String::new(),
                    mac: String::new(),
                },
            );
        };
        add("sensor.t", "d_th");
        add("sensor.h", "d_th");
        add("fan.sample_air_purifier", "d_pur");
        for eid in [
            "sensor.sample_pm25_density",
            "sensor.sample_filter_life_level",
            "sensor.sample_indoor_temperature",
            "sensor.sample_relative_humidity",
        ] {
            add(eid, "d_pur");
        }
        let favs = std::collections::HashSet::new();
        let hidden = std::collections::HashSet::new();
        let (rows, _map, page_h) = build_devs(&states, &metas, &favs, &hidden);
        let by_name = |n: &str| rows.iter().find(|r| r.name.as_str() == n).unwrap();
        let th = by_name("客厅温度");
        assert_eq!(th.kind.as_str(), "th");
        assert!(th.l1.as_str().contains("55"));
        let mp = by_name("小爱");
        assert_eq!(mp.kind.as_str(), "mp");
        assert!(mp.l1.as_str().contains("晴天"));
        assert!(mp.l3.as_str().contains("40"));
        let ap = by_name("净化器");
        assert_eq!(ap.kind.as_str(), "ap");
        assert!(ap.l1.as_str().contains("12"));
        assert!(ap.l2.as_str().contains("80"));
        assert!(ap.l3.as_str().contains("24.5"));
        assert!(page_h > 300.0);
    }

    #[test]
    fn device_page_groups_by_device_id() {
        fn meta_map(entries: &[(&str, &str, &str)]) -> HashMap<String, EntityMeta> {
            entries
                .iter()
                .map(|(eid, did, dname)| {
                    (
                        eid.to_string(),
                        EntityMeta {
                            area: String::new(),
                            device_id: did.to_string(),
                            device_name: dname.to_string(),
                            mac: String::new(),
                        },
                    )
                })
                .collect()
        }
        let tiles = |rows: &[DevRow]| -> Vec<DevRow> {
            rows.iter()
                .filter(|r| r.kind.as_str() != "h")
                .cloned()
                .collect()
        };

        // 测试服务器：开关 + 功率/电流/电压 -> 一张卡
        let states = vec![
            json!({"entity_id":"switch.p","state":"off","attributes":{"friendly_name":"测试服务器 Switch"}}),
            json!({"entity_id":"sensor.p_power","state":"0.0","attributes":{"friendly_name":"测试服务器 Electric Power","device_class":"power","unit_of_measurement":"W"}}),
            json!({"entity_id":"sensor.p_current","state":"0.0","attributes":{"friendly_name":"测试服务器 Electric Current","device_class":"current","unit_of_measurement":"A"}}),
            json!({"entity_id":"sensor.p_voltage","state":"226","attributes":{"friendly_name":"测试服务器 Voltage","device_class":"voltage","unit_of_measurement":"V"}}),
        ];
        let metas = meta_map(&[
            ("switch.p", "d_plug", "测试服务器"),
            ("sensor.p_power", "d_plug", "测试服务器"),
            ("sensor.p_current", "d_plug", "测试服务器"),
            ("sensor.p_voltage", "d_plug", "测试服务器"),
        ]);
        let rows = tiles(&build_devs(&states, &metas, &HashSet::new(), &HashSet::new()).0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind.as_str(), "t");
        assert_eq!(rows[0].name.as_str(), "测试服务器");
        assert!(rows[0].l1.as_str().contains("功率 0.0W"));
        assert!(rows[0].l1.as_str().contains("电流 0.0A"));
        assert!(rows[0].l1.as_str().contains("电压 226V"));

        // 三键开关：同设备 3 个 switch -> 保持 3 张卡
        let states = vec![
            json!({"entity_id":"switch.g_left","state":"off","attributes":{"friendly_name":"三键 Left"}}),
            json!({"entity_id":"switch.g_middle","state":"off","attributes":{"friendly_name":"三键 Middle"}}),
            json!({"entity_id":"switch.g_right","state":"on","attributes":{"friendly_name":"三键 Right"}}),
        ];
        let metas = meta_map(&[
            ("switch.g_left", "d_gang", "三键开关"),
            ("switch.g_middle", "d_gang", "三键开关"),
            ("switch.g_right", "d_gang", "三键开关"),
        ]);
        let rows = tiles(&build_devs(&states, &metas, &HashSet::new(), &HashSet::new()).0);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.kind.as_str() == "t"));

        // 温湿度计：温度 + 湿度 + 电量 -> 一张 th 卡
        let states = vec![
            json!({"entity_id":"sensor.th_t","state":"18.2","attributes":{"friendly_name":"温湿度计 Temperature","device_class":"temperature","unit_of_measurement":"°C"}}),
            json!({"entity_id":"sensor.th_h","state":"71.0","attributes":{"friendly_name":"温湿度计 Humidity","device_class":"humidity","unit_of_measurement":"%"}}),
            json!({"entity_id":"sensor.th_b","state":"80.0","attributes":{"friendly_name":"温湿度计 Battery Level","device_class":"battery","unit_of_measurement":"%"}}),
        ];
        let metas = meta_map(&[
            ("sensor.th_t", "d_th", "温湿度计"),
            ("sensor.th_h", "d_th", "温湿度计"),
            ("sensor.th_b", "d_th", "温湿度计"),
        ]);
        let rows = tiles(&build_devs(&states, &metas, &HashSet::new(), &HashSet::new()).0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind.as_str(), "th");
        assert_eq!(rows[0].name.as_str(), "温湿度计");
        assert_eq!(rows[0].st.as_str(), "18.2°C");
        assert!(rows[0].l1.as_str().contains("湿度 71.0%"));
        assert!(rows[0].l1.as_str().contains("电量 80.0%"));

        // 净化器：fan 主控 + 同设备 sensor/辅助开关 -> 一张 ap 卡
        let states = vec![
            json!({"entity_id":"fan.p_air_purifier","state":"on","attributes":{"friendly_name":"净化器","preset_mode":"Auto","percentage":60}}),
            json!({"entity_id":"switch.p_switch_status","state":"on","attributes":{"friendly_name":"净化器 Air Purifier Power"}}),
            json!({"entity_id":"switch.p_physical_controls_locked","state":"off","attributes":{"friendly_name":"净化器 Child Lock"}}),
            json!({"entity_id":"sensor.p_pm25_density","state":"10.0","attributes":{"friendly_name":"PM2.5","device_class":"pm25","unit_of_measurement":"μg/m³"}}),
            json!({"entity_id":"sensor.p_filter_life_level","state":"11","attributes":{"friendly_name":"滤芯","unit_of_measurement":"%"}}),
            json!({"entity_id":"sensor.p_air_quality","state":"excellent","attributes":{"friendly_name":"空气质量"}}),
        ];
        let metas = meta_map(&[
            ("fan.p_air_purifier", "d_pur", "J.ZAO Humidifying Air Purifier"),
            ("switch.p_switch_status", "d_pur", "J.ZAO Humidifying Air Purifier"),
            ("switch.p_physical_controls_locked", "d_pur", "J.ZAO Humidifying Air Purifier"),
            ("sensor.p_pm25_density", "d_pur", "J.ZAO Humidifying Air Purifier"),
            ("sensor.p_filter_life_level", "d_pur", "J.ZAO Humidifying Air Purifier"),
            ("sensor.p_air_quality", "d_pur", "J.ZAO Humidifying Air Purifier"),
        ]);
        let rows = tiles(&build_devs(&states, &metas, &HashSet::new(), &HashSet::new()).0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind.as_str(), "ap");
        assert_eq!(rows[0].name.as_str(), "J.ZAO Humidifying Air Purifier");
        assert!(rows[0].l1.as_str().contains("10"));
        assert!(rows[0].l2.as_str().contains("11"));
        assert!(rows[0].l3.as_str().contains("excellent"));
    }

    #[test]
    fn device_page_merges_duplicate_integrations_by_mac() {
        let states = vec![
            json!({"entity_id":"media_player.speaker_miot","state":"idle","attributes":{"friendly_name":"Mi AI Speaker Pro Play Control","volume_level":0.39,"supported_features":4343357}}),
            json!({"entity_id":"switch.speaker_sleep_mode","state":"off","attributes":{"friendly_name":"Mi AI Speaker Pro Sleep Mode"}}),
            json!({"entity_id":"media_player.speaker_dlna","state":"idle","attributes":{"friendly_name":"小爱音箱","volume_level":0.21,"supported_features":512575}}),
        ];
        let mut metas: HashMap<String, EntityMeta> = HashMap::new();
        let mut add = |eid: &str, did: &str, dname: &str| {
            metas.insert(
                eid.to_string(),
                EntityMeta {
                    area: "客厅".to_string(),
                    device_id: did.to_string(),
                    device_name: dname.to_string(),
                    mac: "02:00:00:00:00:01".to_string(),
                },
            );
        };
        add("media_player.speaker_miot", "d_miot", "Mi AI Speaker Pro");
        add("switch.speaker_sleep_mode", "d_miot", "Mi AI Speaker Pro");
        add("media_player.speaker_dlna", "d_dlna", "小爱音箱");
        let rows = build_devs(&states, &metas, &HashSet::new(), &HashSet::new()).0;
        let tiles: Vec<&DevRow> = rows.iter().filter(|r| r.kind.as_str() != "h").collect();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].kind.as_str(), "mp");
        assert_eq!(tiles[0].name.as_str(), "Mi AI Speaker Pro");
    }

    // ---- Beszel 协议数据源（solagent / beszel 官方 agent 共用解析）----
    #[test]
    fn host_kind_dispatch_and_strip() {
        // Glances 移除后（2026-12-18）：http(s):// 即自写 agent（beszel JSON over HTTP）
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
    fn parse_beszel_full_row() {
        let v = json!({"info":{"cpu":11.4,"mp":32.1,"dp":37.4,"la":[0.73,0.58,0.51],
            "bb":20296,"dt":44.0,"g":12.0,"bat":[96,5],"u":54391,"v":"solagent/0.1.0"}});
        let r = parse_beszel("测试机", &v);
        assert!(r.online);
        assert!((r.cpu - 11.4).abs() < 0.05);
        assert!((r.mem - 32.1).abs() < 0.05);
        assert!((r.disk - 37.4).abs() < 0.05);
        assert_eq!(r.net_t.as_str(), "20KB/s");
        assert_eq!(r.temp_t.as_str(), "44\u{00b0}C");
        assert_eq!(r.gpu_t.as_str(), "GPU12%");
        assert!(r.detail.contains("负载0.73"), "detail={}", r.detail);
        assert!(r.detail.contains("电池96%(待机)"), "detail={}", r.detail);
        assert!(!r.hot);
    }

    #[test]
    fn parse_beszel_missing_fields_stays_online() {
        let r = parse_beszel("空", &json!({"info":{}}));
        assert!(r.online);
        assert_eq!(r.cpu, 0.0);
        assert_eq!(r.net_t.as_str(), "");
        assert_eq!(r.temp_t.as_str(), "");
        assert!(!r.detail.contains("电池"));
        // 连 info 都没有也不炸
        let r2 = parse_beszel("无info", &json!({}));
        assert!(r2.online);
    }

    #[test]
    fn parse_beszel_bad_values_no_panic() {
        let v = json!({"info":{"cpu":"x","bat":"y","la":[],"dt":-999,"bb":-5,"mp":null}});
        let r = parse_beszel("坏值", &v);
        assert!(r.online);
        assert_eq!(r.cpu, 0.0);
        assert_eq!(r.net_t.as_str(), "");   // 负速率归零 → 空串
        assert_eq!(r.temp_t.as_str(), "");  // 负温度丢弃
        assert!(!r.detail.contains("电池"));
    }

    #[test]
    fn parse_beszel_hot_and_battery_states() {
        let hot = parse_beszel("热", &json!({"info":{"cpu":95.0,"mp":10.0,"dp":10.0}}));
        assert!(hot.hot);
        let hot_t = parse_beszel("热", &json!({"info":{"dt":85.0}}));
        assert!(hot_t.hot);
        for (st, txt) in [(1u64, "空"), (2, "已充满"), (3, "充电中"), (4, "放电中"), (5, "待机")] {
            let r = parse_beszel("b", &json!({"info":{"bat":[50, st]}}));
            assert!(r.detail.contains(txt), "state {} 应显示 {}，detail={}", st, txt, r.detail);
        }
        // 未知 state 显示「未知」，不 panic
        let r = parse_beszel("b", &json!({"info":{"bat":[50, 9]}}));
        assert!(r.detail.contains("电池50%(未知)"));
    }

    #[test]
    fn ssh_addr_split() {
        assert_eq!(ssh_addr("1.2.3.4:18189"), Some(("1.2.3.4", "18189")));
        assert_eq!(ssh_addr("host.local:45676"), Some(("host.local", "45676")));
        assert_eq!(ssh_addr("1.2.3.4"), None);          // 无端口
        assert_eq!(ssh_addr("1.2.3.4:"), None);          // 空端口
        assert_eq!(ssh_addr("1.2.3.4:port"), None);      // 非数字端口
    }

    /// 全链路：scheme 分发 → HTTP 取数 → beszel 解析 → ResRow（本地线程起 mock）
    #[test]
    fn build_res_beszel_http_roundtrip() {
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
        let r = build_res("自写机", &format!("beszel+http://127.0.0.1:{}", port));
        assert!(r.online);
        assert!((r.cpu - 11.4).abs() < 0.05);
        assert_eq!(r.cpu_t.as_str(), "11%");
        assert_eq!(r.mem_t.as_str(), "32%");
        assert_eq!(r.disk_t.as_str(), "37%");
        assert_eq!(r.net_t.as_str(), "20KB/s");
        assert_eq!(r.temp_t.as_str(), "44\u{00b0}C");
        assert_eq!(r.gpu_t.as_str(), "GPU12%");
        assert!(r.detail.contains("负载0.73") && r.detail.contains("电池96%(待机)"));

        // 死端口 → 离线且不 panic（旧 beszel+ 前缀与新裸 http 语义各测一次）
        let dead = build_res("死机", "beszel+http://127.0.0.1:1");
        assert!(!dead.online);
        assert_eq!(dead.detail.as_str(), "离线");
        let dead2 = build_res("死机2", "http://127.0.0.1:1");
        assert!(!dead2.online);
        assert_eq!(dead2.detail.as_str(), "离线");

        // beszel+ssh 无 ssh/连不通 → 离线（不 panic，不影响其它主机）
        let ssh = build_res("ssh死", "beszel+ssh://127.0.0.1:1");
        assert!(!ssh.online);
    }
}
