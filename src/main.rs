slint::include_modules!();

mod lunar;
mod resmon;
#[cfg_attr(not(feature = "kms"), allow(dead_code))]
mod dispsel;
#[cfg(feature = "kms")]
mod kms;

use chrono::{Datelike, Local, Timelike};
use slint::{Model, ModelRc, Timer, TimerMode, VecModel};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_WEATHER_CITY: &str = "广州";
const DEFAULT_LAT: f64 = 23.1294;
const DEFAULT_LON: f64 = 113.2644;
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

/// 默认 HA 地址：优先 SOLUNE_HA_URL，其次内置的默认值。
fn default_ha_url() -> String {
    let env = std::env::var("SOLUNE_HA_URL").ok().unwrap_or_default();
    let cleaned = clean_ha_url_value(&env);
    if !cleaned.is_empty() {
        cleaned
    } else {
        HA.to_string()
    }
}

/// 去掉尾部斜杠并校验 http(s) 地址；非法返回空串。
fn clean_ha_url_value(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('/');
    if t.is_empty() || t.len() > 255 || t.chars().any(|c| c.is_whitespace() || c == '?' || c == '#') {
        return String::new();
    }
    let rest = if let Some(r) = t.strip_prefix("http://") {
        r
    } else if let Some(r) = t.strip_prefix("https://") {
        r
    } else {
        return String::new();
    };
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return String::new();
    }
    t.to_string()
}

fn clean_ha_url(raw: &str) -> String {
    let cleaned = clean_ha_url_value(raw);
    if cleaned.is_empty() {
        default_ha_url()
    } else {
        cleaned
    }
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
    photos: bool,
}
impl Default for PagesCfg {
    fn default() -> Self {
        Self { info: true, devices: true, resources: true, life: true, monitor: true, photos: true }
    }
}
#[derive(Clone, serde::Deserialize, Default)]
#[serde(default)]
struct CountdownItem {
    name: String,
    date: String,
    repeat: bool,
}

#[derive(Clone, serde::Deserialize)]
#[serde(default)]
struct SoluneCfg {
    pages: PagesCfg,
    rotate_seconds: i64,
    refresh_seconds: u64,
    home_switches: Vec<String>,
    home_cols: u32,
    home_rows: u32,
    info_panel: String,
    info_panel_interval: u64,
    photo_dir: String,
    photo_interval: u64,
    rotation: u32,
    brightness: i32,
    auto_brightness: bool,
    screen_timeout: i64,
    resolution: String,
    screen: String,
    indoor_temp_entity: String,
    indoor_humidity_entity: String,
    ha_url: String,
    countdowns: Vec<CountdownItem>,
    weather_city: String,
    weather_lat: f64,
    weather_lon: f64,
}
impl Default for SoluneCfg {
    fn default() -> Self {
        Self {
            pages: PagesCfg::default(),
            rotate_seconds: 0,
            refresh_seconds: 4,
            home_switches: Vec::new(),
            home_cols: 2,
            home_rows: 4,
            info_panel: "switches".to_string(),
            info_panel_interval: 10,
            photo_dir: String::new(),
            photo_interval: 15,
            rotation: 0,
            brightness: 0,
            auto_brightness: false,
            screen_timeout: 0,
            resolution: String::new(),
            screen: String::new(),
            indoor_temp_entity: String::new(),
            indoor_humidity_entity: String::new(),
            ha_url: default_ha_url(),
            countdowns: Vec::new(),
            weather_city: DEFAULT_WEATHER_CITY.to_string(),
            weather_lat: DEFAULT_LAT,
            weather_lon: DEFAULT_LON,
        }
    }
}
/// 分辨率字符串必须为空（自动）或 WxH，且尺寸在合理范围内。
fn valid_resolution(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let Some((w, h)) = s.split_once('x') else {
        return false;
    };
    match (w.parse::<u32>(), h.parse::<u32>()) {
        (Ok(w), Ok(h)) => (1..=16384).contains(&w) && (1..=16384).contains(&h),
        _ => false,
    }
}

/// 首选屏幕标识：为空（自动）或 DRM 连接器名（`接口-序号`，如 `eDP-1`/`HDMI-A-1`）。
/// 仅允许 ASCII 字母数字与连字符，且形如 `名字-序号`，防止 JSON 注入与非法值。
fn valid_screen(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    if s.len() > 32 {
        return false;
    }
    let Some((name, idx)) = s.rsplit_once('-') else {
        return false;
    };
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !idx.is_empty()
        && idx.chars().all(|c| c.is_ascii_digit())
}

impl SoluneCfg {
    fn sanitize(mut self) -> Self {
        // 全关时兜底保留信息页，避免黑屏
        if !(self.pages.info || self.pages.devices || self.pages.resources
            || self.pages.life || self.pages.monitor || self.pages.photos)
        {
            self.pages.info = true;
        }
        self.ha_url = clean_ha_url(&self.ha_url);
        self.rotate_seconds = self.rotate_seconds.clamp(0, 3600);
        self.refresh_seconds = self.refresh_seconds.clamp(2, 30);
        self.home_switches = std::mem::take(&mut self.home_switches)
            .into_iter()
            .take(16)
            .map(|s| s.trim().to_string())
            .collect();
        self.home_cols = self.home_cols.clamp(1, 4);
        self.home_rows = self.home_rows.clamp(1, 4);
        self.info_panel = match self.info_panel.trim() {
            "switches" | "resources" | "todos" | "notes" | "todo_notes" | "album" => {
                self.info_panel.trim().to_string()
            }
            _ => "switches".to_string(),
        };
        self.info_panel_interval = self.info_panel_interval.clamp(3, 3600);
        self.photo_dir = self
            .photo_dir
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(512)
            .collect::<String>()
            .trim()
            .to_string();
        self.photo_interval = self.photo_interval.clamp(3, 3600);
        self.rotation = match self.rotation {
            90 | 180 | 270 => self.rotation,
            _ => 0,
        };
        self.brightness = self.brightness.clamp(0, 100);
        self.screen_timeout = self.screen_timeout.clamp(0, 86400);
        self.resolution = self.resolution.trim().to_ascii_lowercase();
        if !valid_resolution(&self.resolution) {
            self.resolution.clear();
        }
        self.screen = self.screen.trim().to_string();
        if !valid_screen(&self.screen) {
            self.screen.clear();
        }
        self.indoor_temp_entity = clean_sensor_entity(&self.indoor_temp_entity);
        self.indoor_humidity_entity = clean_sensor_entity(&self.indoor_humidity_entity);
        self.countdowns = std::mem::take(&mut self.countdowns)
            .into_iter()
            .filter_map(|it| {
                let name: String = it
                    .name
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(24)
                    .collect();
                let name = name.trim().to_string();
                let date = it.date.trim().to_string();
                let db = date.as_bytes();
                if name.is_empty()
                    || date.len() != 10
                    || db[4] != b'-'
                    || db[7] != b'-'
                    || chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").is_err()
                {
                    return None;
                }
                Some(CountdownItem { name, date, repeat: it.repeat })
            })
            .take(12)
            .collect();
        self.weather_city = self
            .weather_city
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(24)
            .collect();
        if self.weather_city.is_empty() {
            self.weather_city = DEFAULT_WEATHER_CITY.to_string();
        }
        if !(self.weather_lat.is_finite() && (-90.0..=90.0).contains(&self.weather_lat)) {
            self.weather_lat = DEFAULT_LAT;
        }
        if !(self.weather_lon.is_finite() && (-180.0..=180.0).contains(&self.weather_lon)) {
            self.weather_lon = DEFAULT_LON;
        }
        self
    }
    fn enabled_pages(&self) -> Vec<i32> {
        let mut v = Vec::new();
        if self.pages.info { v.push(0); }
        if self.pages.devices { v.push(1); }
        if self.pages.resources { v.push(2); }
        if self.pages.life { v.push(3); }
        if self.pages.monitor { v.push(4); }
        if self.pages.photos { v.push(5); }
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
    ui.set_page_photos_enabled(c.pages.photos);
    ui.set_weather_place(c.weather_city.as_str().into());
    ui.set_home_cols(c.home_cols as i32);
    ui.set_home_rows(c.home_rows as i32);
    ui.set_info_panel(c.info_panel.as_str().into());
    apply_countdowns(ui, c);
}

fn home_slot_count(c: &SoluneCfg) -> usize {
    (c.home_cols * c.home_rows) as usize
}

/// 合法的 sensor 实体 ID；非法/空返回空串（自动选择）。
fn clean_sensor_entity(s: &str) -> String {
    let t = s.trim();
    if t.len() > 7
        && t.len() <= 128
        && t.starts_with("sensor.")
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        t.to_string()
    } else {
        String::new()
    }
}

fn is_demo_sensor(e: &serde_json::Value) -> bool {
    let eid = e["entity_id"].as_str().unwrap_or("").to_lowercase();
    let name = e["attributes"]["friendly_name"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    name.contains("演示") || name.contains("demo") || eid.contains("demo")
}

fn valid_reading(e: &serde_json::Value, class: &str) -> bool {
    let eid = e["entity_id"].as_str().unwrap_or("");
    if !eid.starts_with("sensor.") {
        return false;
    }
    if e["attributes"]["device_class"].as_str().unwrap_or("") != class {
        return false;
    }
    if is_demo_sensor(e) {
        return false;
    }
    let st = e["state"].as_str().unwrap_or("").trim();
    matches!(st.parse::<f64>(), Ok(v) if v.is_finite())
}

fn fmt_reading(e: &serde_json::Value, fallback_unit: &str) -> String {
    let st = e["state"].as_str().unwrap_or("").trim();
    let unit = e["attributes"]["unit_of_measurement"]
        .as_str()
        .unwrap_or(fallback_unit);
    format!("{}{}", st, unit)
}

/// 室内温湿度选择：
/// - 手动指定时只接受该实体且必须有效（有效数字、非演示）；无效则不显示室内。
/// - 自动：有效数字、非演示；温度优先「客厅」区域，否则第一个有效温度计；
///   湿度优先同一 device_id，其次同区域。
fn pick_indoor(
    states: &[serde_json::Value],
    metas: &HashMap<String, EntityMeta>,
    temp_pref: &str,
    hum_pref: &str,
) -> Option<(String, String)> {
    let temp = if !temp_pref.is_empty() {
        states.iter().find(|e| {
            e["entity_id"].as_str() == Some(temp_pref) && valid_reading(e, "temperature")
        })
    } else {
        let mut fallback: Option<&serde_json::Value> = None;
        let mut living: Option<&serde_json::Value> = None;
        for e in states {
            if !valid_reading(e, "temperature") {
                continue;
            }
            let eid = e["entity_id"].as_str().unwrap_or("");
            let area = metas.get(eid).map(|m| m.area.as_str()).unwrap_or("");
            if area.contains("客厅") {
                living = Some(e);
                break;
            }
            if fallback.is_none() {
                fallback = Some(e);
            }
        }
        living.or(fallback)
    };
    let temp = temp?;
    let temp_eid = temp["entity_id"].as_str().unwrap_or("");
    let temp_meta = metas.get(temp_eid);
    let hum = if !hum_pref.is_empty() {
        states.iter().find(|e| {
            e["entity_id"].as_str() == Some(hum_pref) && valid_reading(e, "humidity")
        })
    } else {
        let mut same_dev: Option<&serde_json::Value> = None;
        let mut same_area: Option<&serde_json::Value> = None;
        for e in states {
            if !valid_reading(e, "humidity") {
                continue;
            }
            let eid = e["entity_id"].as_str().unwrap_or("");
            if let (Some(tm), Some(hm)) = (temp_meta, metas.get(eid)) {
                if !tm.device_id.is_empty() && tm.device_id == hm.device_id {
                    same_dev = Some(e);
                    break;
                }
                if same_area.is_none() && !tm.area.is_empty() && tm.area == hm.area {
                    same_area = Some(e);
                }
            }
        }
        same_dev.or(same_area)
    };
    let hum_text = hum.map(|e| fmt_reading(e, "%")).unwrap_or_default();
    Some((fmt_reading(temp, "°C"), hum_text))
}

/// 相册线程何时需要运行：相册页可见，或首页右侧区块正在显示相册轮播。
fn photos_needed(page: i32, c: &SoluneCfg) -> bool {
    (page == 5 && c.pages.photos) || (page == 0 && c.pages.info && c.info_panel == "album")
}

/// fnOS 包运行时，相册目录必须位于已授权目录内（`TRIM_DATA_ACCESSIBLE_PATHS` 等）。
/// 主线桌面没有这些环境变量，保持原有行为。
fn photo_dir_allowed(dir: &str) -> bool {
    let fnos = std::env::var("TRIM_PKGVAR").is_ok()
        || std::env::var("TRIM_APPDEST").is_ok()
        || std::env::var("TRIM_DATA_ACCESSIBLE_PATHS").is_ok()
        || std::env::var("TRIM_DATA_SHARE_PATHS").is_ok();
    if !fnos {
        return true;
    }
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for key in ["TRIM_DATA_ACCESSIBLE_PATHS", "TRIM_DATA_SHARE_PATHS"] {
        if let Ok(v) = std::env::var(key) {
            for part in v.split(':') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                if let Ok(c) = std::fs::canonicalize(p) {
                    roots.push(c);
                }
            }
        }
    }
    for key in ["TRIM_PKGVAR", "TRIM_APPDEST"] {
        if let Ok(v) = std::env::var(key) {
            let p = v.trim();
            if !p.is_empty() {
                if let Ok(c) = std::fs::canonicalize(p) {
                    roots.push(c);
                }
            }
        }
    }
    let Ok(target) = std::fs::canonicalize(dir) else {
        return false;
    };
    roots.iter().any(|r| target.starts_with(r))
}

/// 递归列出相册目录里的图片路径（最多 4 层、2000 张，按文件名排序）。
fn list_photos(dir: &str) -> Vec<String> {
    fn walk(p: &std::path::Path, depth: usize, out: &mut Vec<String>) {
        if depth > 4 || out.len() >= 2000 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(p) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= 2000 {
                break;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                walk(&path, depth + 1, out);
            } else if ft.is_file() {
                let ext = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif") {
                    if let Some(s) = path.to_str() {
                        out.push(s.to_string());
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let d = dir.trim();
    if d.is_empty() {
        return out;
    }
    if !photo_dir_allowed(d) {
        eprintln!("solune: 相册目录未授权，拒绝读取: {d}");
        return out;
    }
    walk(std::path::Path::new(d), 0, &mut out);
    out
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
    sun_text: String,
    aqi: String,
    hourly: Vec<HourRow>,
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
    use crate::{FcastRow, HourRow};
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
&timezone=Asia%2FShanghai&forecast_days=6&hourly=temperature_2m&forecast_hours=24",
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
            let m2 = format!("湿度 {:.0}%    风 {:.0}km/h", hum, wind);
            let sun_text = format!("日出 {}    日落 {}", sunrise, sunset);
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
            // 逐小时（最多未来 6 小时，拆成小时/温度两段供卡片网格显示）
            let mut hourly: Vec<HourRow> = Vec::new();
            if let Some(h) = v.get("hourly") {
                let times = h["time"].as_array().cloned().unwrap_or_default();
                let temps = h["temperature_2m"].as_array().cloned().unwrap_or_default();
                for i in 0..times.len().min(temps.len()).min(24) {
                    let hh = times[i].as_str().unwrap_or("").get(11..13).unwrap_or("");
                    let tv = temps[i].as_f64().unwrap_or(0.0);
                    hourly.push(HourRow {
                        time: format!("{}时", hh).into(),
                        temp: format!("{:.0}\u{00b0}", tv).into(),
                    });
                }
            }
            Ok(Snapshot {
                temp,
                cond,
                m1,
                m2,
                sun_text,
                aqi,
                hourly,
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
    base: String,
}
impl HaClient {
    fn new(rt: String, base: String) -> Self {
        HaClient { rt, at: String::new(), base }
    }
    fn mint(&mut self) -> Result<(), String> {
        let v: serde_json::Value = ureq::post(&format!("{}/auth/token", self.base))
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
        let url = format!("{}/api/states", self.base);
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
        let url = format!("{}/api/services/{domain}/{service}", self.base);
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
        let url = format!("{}{path_q}", self.base);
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
        let url = format!("{}{path_q}", self.base);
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

/// 首页可编排开关：按配置槽位映射 HA 实体状态；未设置（空槽）的直接不返回。
/// 返回项的 idx 保留原槽位下标（0..8），供 toggle 回调按配置取实体。
fn build_home_switches(
    states: &[serde_json::Value],
    ids: &[String],
) -> Vec<HomeSwitchRow> {
    ids.iter()
        .enumerate()
        .take(16)
        .filter_map(|(i, raw)| {
            let eid = raw.trim();
            if eid.is_empty() {
                return None;
            }
            match states
                .iter()
                .find(|e| e["entity_id"].as_str() == Some(eid))
            {
                Some(e) => {
                    let st = e["state"].as_str().unwrap_or("");
                    let ok = !matches!(st, "unavailable" | "unknown");
                    // 首页「设备控制」显示实体名称（friendly_name），缺失时退回 entity_id。
                    let name = e["attributes"]["friendly_name"]
                        .as_str()
                        .unwrap_or(eid)
                        .to_string();
                    Some(HomeSwitchRow {
                        idx: i as i32,
                        name: name.into(),
                        on: ok && st == "on",
                        ok,
                    })
                }
                None => Some(HomeSwitchRow {
                    idx: i as i32,
                    name: eid.into(),
                    on: false,
                    ok: false,
                }),
            }
        })
        .collect()
}

struct ClockMedia {
    title: String,
    sub: String,
    volume: String,
    volume_val: f32,
    progress: Option<f32>,
    playing: bool,
    eid: String,
}

fn is_xiaoai_speaker(eid: &str, e: &serde_json::Value, meta: Option<&EntityMeta>) -> bool {
    let name = e["attributes"]["friendly_name"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    let dev = meta.map(|m| m.device_name.to_lowercase()).unwrap_or_default();
    let id = eid.to_lowercase();
    let hay = format!("{} {} {}", id, name, dev);
    hay.contains("小爱")
        || hay.contains("xiaomi")
        || hay.contains("xiaoai")
        || hay.contains("xiao_ai")
        || hay.contains("mi ai speaker")
}

/// 时间块的小爱音响迷你播放条。
/// 同一台音箱在 HA 里常有两个 media_player（Xiaomi Miot + DLNA），按 MAC 归组：
/// 状态取组内任一 playing/paused，控制优先选支持暂停/上一首/下一首的实体（MIoT），
/// 歌名/歌手取组内非空值（通常只有 DLNA 实体有）。空闲/不可用/未播放返回 None（不显示）。
fn find_clock_media(
    states: &[serde_json::Value],
    metas: &HashMap<String, EntityMeta>,
) -> Option<ClockMedia> {
    let mut groups: HashMap<String, Vec<&serde_json::Value>> = HashMap::new();
    for e in states {
        let eid = e["entity_id"].as_str().unwrap_or("");
        if !eid.starts_with("media_player.") {
            continue;
        }
        let key = metas
            .get(eid)
            .map(|m| m.mac.trim().to_lowercase())
            .filter(|m| !m.is_empty())
            .map(|m| format!("mac:{}", m))
            .unwrap_or_else(|| format!("eid:{}", eid));
        groups.entry(key).or_default().push(e);
    }
    let mut best: Option<((u8, u8), ClockMedia)> = None;
    for members in groups.values() {
        let is_xiaoai = members.iter().any(|e| {
            let eid = e["entity_id"].as_str().unwrap_or("");
            is_xiaoai_speaker(eid, e, metas.get(eid))
        });
        if !is_xiaoai {
            continue;
        }
        let playing = members.iter().any(|e| e["state"] == "playing");
        let paused = members.iter().any(|e| e["state"] == "paused");
        if !playing && !paused {
            continue;
        }
        let mut ctl: Option<&serde_json::Value> = None;
        let mut ctl_score = -1i32;
        for e in members {
            let f = e["attributes"]["supported_features"].as_u64().unwrap_or(0);
            let mut score = 0;
            if f & 1 != 0 { score += 1; }         // PAUSE
            if f & (1 << 4) != 0 { score += 1; }  // PREVIOUS_TRACK
            if f & (1 << 5) != 0 { score += 1; }  // NEXT_TRACK
            if f & (1 << 14) != 0 { score += 1; } // PLAY
            if score > ctl_score {
                ctl_score = score;
                ctl = Some(e);
            }
        }
        let ctl = ctl?;
        let eid = ctl["entity_id"].as_str().unwrap_or("").to_string();
        let attr = |key: &str| -> String {
            members
                .iter()
                .filter_map(|e| e["attributes"][key].as_str())
                .map(|s| s.trim())
                .find(|s| !s.is_empty())
                .unwrap_or("")
                .to_string()
        };
        let real_title = attr("media_title");
        let artist = attr("media_artist");
        let has_real_title = !real_title.is_empty();
        let title = if has_real_title {
            real_title
        } else {
            members
                .iter()
                .filter_map(|e| e["attributes"]["friendly_name"].as_str())
                .find(|s| s.contains("小爱"))
                .or_else(|| {
                    members
                        .iter()
                        .filter_map(|e| e["attributes"]["friendly_name"].as_str())
                        .next()
                })
                .unwrap_or("小爱音箱")
                .to_string()
        };
        let state_txt = if playing { "播放中" } else { "已暂停" };
        let sub = if artist.is_empty() {
            state_txt.to_string()
        } else {
            format!("{} · {}", state_txt, artist)
        };
        // 音量优先取控制实体的 volume_level（0..1），其次 speaker.volume（0..100）
        let vol = ctl["attributes"]["volume_level"]
            .as_f64()
            .or_else(|| ctl["attributes"]["speaker.volume"].as_f64().map(|v| v / 100.0))
            .or_else(|| members.iter().find_map(|e| e["attributes"]["volume_level"].as_f64()))
            .or_else(|| {
                members
                    .iter()
                    .find_map(|e| e["attributes"]["speaker.volume"].as_f64().map(|v| v / 100.0))
            });
        let (volume, volume_val) = match vol {
            Some(v) => {
                let vv = v.clamp(0.0, 1.0);
                (format!("音量 {:.0}%", vv * 100.0), vv as f32)
            }
            None => ("音量 --".to_string(), 0.0),
        };
        // 播放进度：组内任一实体同时给出 duration 和 position 即可（DLNA 通常有）；
        // 播放中若带 media_position_updated_at，则按已过去时间外推，暂停时用静态位置。
        let mut progress: Option<f32> = None;
        for e in members {
            let dur = e["attributes"]["media_duration"].as_f64().filter(|d| *d > 0.0);
            let pos = e["attributes"]["media_position"].as_f64();
            if let (Some(dur), Some(pos)) = (dur, pos) {
                let mut p = pos;
                if playing {
                    if let Some(ts) = e["attributes"]["media_position_updated_at"].as_str() {
                        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
                            let elapsed = (chrono::Utc::now() - dt.with_timezone(&chrono::Utc))
                                .num_seconds()
                                .max(0) as f64;
                            if elapsed <= 3600.0 {
                                p += elapsed as f64;
                            }
                        }
                    }
                }
                progress = Some((p / dur).clamp(0.0, 1.0) as f32);
                break;
            }
        }
        let score = (
            if playing { 0u8 } else { 1u8 },
            if has_real_title { 0u8 } else { 1u8 },
        );
        if best.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
            best = Some((
                score,
                ClockMedia {
                    title,
                    sub,
                    volume,
                    volume_val,
                    progress,
                    playing,
                    eid,
                },
            ));
        }
    }
    best.map(|(_, m)| m)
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
            col: 0,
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
                col: col as i32,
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
    ui.set_sun_text(s.sun_text.as_str().into());
    ui.set_aqi(s.aqi.as_str().into());
    ui.set_hourly(ModelRc::new(VecModel::from(s.hourly.clone())));
    ui.set_fcast(ModelRc::new(VecModel::from(s.fcast.clone())));
}

/// 切换天气地区时先清空旧地区数据，避免新地区名配旧数据造成误读；
/// 新数据到达后由 apply_weather 覆盖。
fn clear_weather(ui: &Dashboard) {
    ui.set_temp("--".into());
    ui.set_cond("--".into());
    ui.set_m1("".into());
    ui.set_m2("".into());
    ui.set_sun_text("".into());
    ui.set_aqi("".into());
    ui.set_hourly(ModelRc::new(VecModel::from(Vec::new())));
    ui.set_fcast(ModelRc::new(VecModel::from(Vec::new())));
}

fn build_countdown_rows(items: &[CountdownItem], today: chrono::NaiveDate) -> Vec<CountdownRow> {
    use chrono::{Datelike, NaiveDate};
    struct Built {
        name: String,
        date_text: String,
        remain_text: String,
        days: i64,
    }
    let mut out: Vec<Built> = Vec::new();
    for it in items {
        let Ok(d) = NaiveDate::parse_from_str(it.date.trim(), "%Y-%m-%d") else { continue; };
        let name = it.name.trim();
        if name.is_empty() {
            continue;
        }
        let target = if it.repeat {
            let (m, day) = (d.month(), d.day());
            let mut y = today.year();
            let mut cand = NaiveDate::from_ymd_opt(y, m, day);
            // 2 月 29 日等：当年度无此日期时向后找最近的可出现年份
            while cand.is_none() && y < today.year() + 8 {
                y += 1;
                cand = NaiveDate::from_ymd_opt(y, m, day);
            }
            let mut t = cand.unwrap_or(d);
            if t < today {
                let mut ny = today.year() + 1;
                let mut next = NaiveDate::from_ymd_opt(ny, m, day);
                while next.is_none() && ny < today.year() + 8 {
                    ny += 1;
                    next = NaiveDate::from_ymd_opt(ny, m, day);
                }
                if let Some(n) = next {
                    t = n;
                }
            }
            t
        } else {
            d
        };
        let days = (target - today).num_days();
        let remain_text = if days == 0 {
            "今天".to_string()
        } else if days > 0 {
            format!("还有 {} 天", days)
        } else {
            format!("已过 {} 天", -days)
        };
        let date_text = if it.repeat {
            format!("每年 {:02}-{:02}", target.month(), target.day())
        } else {
            target.format("%Y-%m-%d").to_string()
        };
        out.push(Built { name: name.to_string(), date_text, remain_text, days });
    }
    // 未到期的按临近顺序在前，已过去的按最近在前
    out.sort_by_key(|b| if b.days >= 0 { (0i64, b.days) } else { (1i64, -b.days) });
    out.into_iter()
        .map(|b| CountdownRow {
            name: b.name.into(),
            date_text: b.date_text.into(),
            remain_text: b.remain_text.into(),
            days: b.days.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        })
        .collect()
}

fn apply_countdowns(ui: &Dashboard, c: &SoluneCfg) {
    let rows = build_countdown_rows(&c.countdowns, Local::now().date_naive());
    ui.set_countdowns(ModelRc::new(VecModel::from(rows)));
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

/// 解析 `xrandr --query` 首行里的当前屏幕分辨率（如 `current 2548 x 1365`）。
fn parse_xrandr_current(line: &str) -> Option<(u32, u32)> {
    let mut it = line.split_whitespace();
    while let Some(t) = it.next() {
        if t == "current" {
            let w = it.next()?.parse::<u32>().ok()?;
            if it.next()? != "x" {
                return None;
            }
            let h = it.next()?.trim_end_matches(',').parse::<u32>().ok()?;
            return Some((w, h));
        }
    }
    None
}

fn screen_size() -> Option<(u32, u32)> {
    let out = std::process::Command::new("xrandr")
        .arg("--query")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    parse_xrandr_current(txt.lines().next().unwrap_or(""))
}

/// 以 1366×768 为设计基准按屏幕分辨率等比缩放：取宽高比例中较小者，
/// 保证逻辑画布不小于设计尺寸，避免高分辨率小屏或超宽屏下布局被挤坏。
fn ui_scale_for(w: u32, h: u32) -> f64 {
    ((w as f64 / 1366.0).min(h as f64 / 768.0)).clamp(0.4, 4.0)
}

/// 在创建窗口前设置 winit 的缩放系数；`SOLUNE_SCALE` 显式指定时优先。
/// 返回 (生效缩放, 是否自动跟随屏幕尺寸)。
fn init_ui_scale() -> (f64, bool) {
    if let Ok(s) = std::env::var("SOLUNE_SCALE") {
        if let Ok(v) = s.trim().parse::<f64>() {
            if v > 0.0 {
                std::env::set_var("WINIT_X11_SCALE_FACTOR", format!("{:.4}", v));
                return (v, false);
            }
        }
    }
    match screen_size() {
        Some((w, h)) => {
            let s = ui_scale_for(w, h);
            std::env::set_var("WINIT_X11_SCALE_FACTOR", format!("{:.4}", s));
            (s, true)
        }
        None => (1.0, false),
    }
}

/// 屏幕分辨率（或旋转）变化后，winit 的缩放系数只在启动时读取一次；
/// 直接 exec 自身（保持同一进程与 X 会话），带上新的缩放系数和当前页。
fn restart_with_scale(ui: &Dashboard, scale: f64) {
    use std::os::unix::process::CommandExt;
    let page = ui.get_page();
    if let Ok(exe) = std::env::current_exe() {
        let err = std::process::Command::new(exe)
            .env("WINIT_X11_SCALE_FACTOR", format!("{:.4}", scale))
            .env("SOLUNE_START_PAGE", page.to_string())
            .exec();
        eprintln!("solune: restart for scale {:.4} failed: {err}", scale);
    }
    std::process::exit(1);
}

fn main() -> Result<(), slint::PlatformError> {
    #[cfg(feature = "kms")]
    let kms_mode = crate::kms::is_kms_mode();
    #[cfg(not(feature = "kms"))]
    let kms_mode = false;
    #[cfg(feature = "kms")]
    if kms_mode {
        let c0 = load_cfg(&config_file());
        if let Err(e) = crate::kms::init(
            c0.rotation,
            &c0.resolution,
            &c0.screen,
            c0.brightness,
            c0.auto_brightness,
            c0.screen_timeout,
        ) {
            eprintln!("solune: {e}");
            if let Ok(p) = std::env::var("SOLUNE_ERROR_FILE") {
                let _ = std::fs::write(p, format!("{e}\n"));
            }
            return Err(slint::PlatformError::Other(e));
        }
    }
    let (ui_scale, auto_scale) = if kms_mode {
        #[cfg(feature = "kms")]
        {
            (crate::kms::scale(), false)
        }
        #[cfg(not(feature = "kms"))]
        {
            (1.0, false)
        }
    } else {
        init_ui_scale()
    };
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
    let initial_cfg = cfg_arc.lock().unwrap().clone();
    apply_cfg(&ui, &initial_cfg);
    {
        let n = home_slot_count(&initial_cfg);
        let ids: Vec<String> = initial_cfg.home_switches.iter().take(n).cloned().collect();
        ui.set_home_switches(ModelRc::new(VecModel::from(build_home_switches(
            &[],
            &ids,
        ))));
    }
    // HA 客户端 + 设备映射（地址来自配置，设置页可改）
    let rt = std::fs::read_to_string(token_file()).unwrap_or_default().trim().to_string();
    let client = Arc::new(Mutex::new(HaClient::new(rt, initial_cfg.ha_url.clone())));
    let res_visible = Arc::new(std::sync::atomic::AtomicBool::new(
        ui.get_page() == 2 && initial_cfg.pages.resources,
    ));
    let photos_visible = Arc::new(std::sync::atomic::AtomicBool::new(photos_needed(
        ui.get_page(),
        &initial_cfg,
    )));
    // 天气地区：配置热读发现坐标变化时，通知天气线程立即重取
    let (weather_tx, weather_rx) = std::sync::mpsc::channel::<(f64, f64)>();
    let initial_weather_loc = (initial_cfg.weather_lat, initial_cfg.weather_lon);
    let last_touch: Arc<std::sync::atomic::AtomicI64> =
        Arc::new(std::sync::atomic::AtomicI64::new(Local::now().timestamp()));

    // 日出/日落（供昼夜主题）+ 室外天气（供室内外对照）
    let sun_arc: Arc<Mutex<(f64, f64)>> = Arc::new(Mutex::new((6.0, 18.0)));
    let outdoor_arc: Arc<Mutex<(String, String)>> = Arc::new(Mutex::new((String::new(), String::new())));

    // 时钟 + 昼夜背景 + 配置热读/轮播
    let wk = ui.as_weak();
    let sun_clock = sun_arc.clone();
    let cfg_timer = cfg_arc.clone();
    let client_timer = client.clone();
    let touch_timer = last_touch.clone();
    let res_visible_timer = res_visible.clone();
    let photos_visible_timer = photos_visible.clone();
    let weather_tx_timer = weather_tx.clone();
    let mut last_weather_loc = initial_weather_loc;
    let mut last_cfg_m = mtime(&config_file());
    let mut last_rotate_ts = Local::now().timestamp();
    let mut last_day = Local::now().date_naive();
    let mut win_seen: (u32, u32) = (0, 0);
    let mut settle = 2u8;
    let mut scale_checked = false;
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
                    #[cfg(feature = "kms")]
                    if crate::kms::is_kms_mode() {
                        let _ = crate::kms::apply_config(
                            c.rotation,
                            &c.resolution,
                            &c.screen,
                            c.brightness,
                            c.auto_brightness,
                            c.screen_timeout,
                            ui.get_page(),
                        );
                    }
                    let loc = (c.weather_lat, c.weather_lon);
                    if loc != last_weather_loc {
                        last_weather_loc = loc;
                        clear_weather(&ui);
                        let _ = weather_tx_timer.send(loc);
                    }
                    // HA 地址变化：切换客户端 base 并清空 access token，下次轮询重新 mint
                    {
                        let mut cl = client_timer.lock().unwrap();
                        if cl.base != c.ha_url {
                            cl.base = c.ha_url.clone();
                            cl.at.clear();
                        }
                    }
                    *cfg_timer.lock().unwrap() = c;
                }
            }
            let c = cfg_timer.lock().unwrap().clone();
            // 倒数日按天刷新（跨零点后「还有 N 天」自动更新）
            let today = now.date_naive();
            if today != last_day {
                last_day = today;
                apply_countdowns(&ui, &c);
            }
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
            res_visible_timer.store(
                ui.get_page() == 2 && c.pages.resources,
                std::sync::atomic::Ordering::Relaxed,
            );
            photos_visible_timer.store(
                photos_needed(ui.get_page(), &c),
                std::sync::atomic::Ordering::Relaxed,
            );
            // 首页右侧区块轮播索引：主机资源按主机轮播；待办与便签每 N 秒切换
            let panel_slot = now.timestamp() / c.info_panel_interval.max(1) as i64;
            let panel_idx: i32 = match c.info_panel.as_str() {
                "resources" => {
                    let n = ui.get_resources().row_count();
                    if n > 1 {
                        panel_slot.rem_euclid(n as i64) as i32
                    } else {
                        0
                    }
                }
                "todo_notes" => panel_slot.rem_euclid(2) as i32,
                _ => 0,
            };
            ui.set_panel_index(panel_idx);
            // 分辨率/旋转变化会改变全屏窗口的物理尺寸；等尺寸稳定后按新屏幕重算缩放，
            // 需要时 exec 自身换一个缩放系数（winit 只读取一次环境变量）。
            if auto_scale {
                let sz = ui.window().size();
                let cur = (sz.width, sz.height);
                if cur != win_seen {
                    win_seen = cur;
                    settle = 2;
                    scale_checked = false;
                } else if settle > 0 {
                    settle -= 1;
                    if settle == 0 && !scale_checked {
                        scale_checked = true;
                        let want = ui_scale_for(cur.0, cur.1);
                        if (want - ui_scale).abs() > 0.02 {
                            restart_with_scale(&ui, want);
                        }
                    }
                }
            }
        }
    });

    // 天气线程
    let ww = ui.as_weak();
    let sun_w = sun_arc.clone();
    let out_w = outdoor_arc.clone();
    let mut weather_loc = initial_weather_loc;
    std::thread::spawn(move || {
        let mut next_fetch = Instant::now();
        loop {
            let now = Instant::now();
            if now >= next_fetch {
                let p = provider::OpenMeteo { lat: weather_loc.0, lon: weather_loc.1 };
                // 取数失败（DNS/TLS/超时）时 60 秒后重试；成功后保持 15 分钟刷新，
                // 避免一次失败就把天气卡空置 15 分钟。
                next_fetch = now + match provider::DataProvider::fetch(&p) {
                    Ok(snap) => {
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
                        Duration::from_secs(15 * 60)
                    }
                    Err(e) => {
                        eprintln!("weather fetch failed: {e}");
                        Duration::from_secs(60)
                    }
                };
                continue;
            }
            let wait = next_fetch - now;
            match weather_rx.recv_timeout(wait) {
                Ok(loc) => {
                    if loc != weather_loc {
                        weather_loc = loc;
                        next_fetch = Instant::now(); // 换了地区，立即刷新
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(wait);
                }
            }
        }
    });

    // 相册轮播线程：只在相册页可见且启用时加载照片
    let w_ph = ui.as_weak();
    let cfg_ph = cfg_arc.clone();
    let photos_visible_w = photos_visible.clone();
    std::thread::spawn(move || {
        let mut last_dir: Option<String> = None;
        let mut last_interval: u64 = 0;
        let mut photos: Vec<String> = Vec::new();
        let mut idx: usize = 0;
        let mut next_at = Instant::now();
        let mut was_visible = false;
        let mut last_scan = Instant::now();
        let mut last_info = String::new();
        loop {
            let (dir, interval) = {
                let c = cfg_ph.lock().unwrap();
                (c.photo_dir.clone(), c.photo_interval)
            };
            let visible = photos_visible_w.load(std::sync::atomic::Ordering::Relaxed);
            if !visible {
                was_visible = false;
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
            let now = Instant::now();
            if !was_visible {
                was_visible = true;
                next_at = now;
                last_info.clear();
            }
            let dir_changed = last_dir.as_deref() != Some(dir.as_str());
            let rescan =
                dir_changed || (photos.is_empty() && last_scan.elapsed() >= Duration::from_secs(5));
            if rescan {
                last_scan = now;
                last_dir = Some(dir.clone());
                let fresh = list_photos(&dir);
                if dir_changed || fresh != photos {
                    photos = fresh;
                    idx = 0;
                    last_info.clear();
                    next_at = now;
                }
            }
            if interval != last_interval {
                if last_interval != 0 {
                    let soon = now + Duration::from_secs(interval);
                    if next_at > soon {
                        next_at = soon;
                    }
                }
                last_interval = interval;
            }
            if photos.is_empty() {
                let info = if dir.is_empty() {
                    "未配置相册目录，请在设置页「相册」中填写".to_string()
                } else {
                    format!("目录中没有图片：{}", dir)
                };
                if info != last_info {
                    last_info = info.clone();
                    let w = w_ph.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            ui.set_photo_has(false);
                            ui.set_photo_name("".into());
                            ui.set_photo_info(info.as_str().into());
                        }
                    });
                }
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
            if now >= next_at {
                let total = photos.len();
                let path = photos[idx].clone();
                let name = std::path::Path::new(&path)
                    .strip_prefix(&dir)
                    .ok()
                    .and_then(|x| x.to_str())
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        std::path::Path::new(&path)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_string()
                    });
                let info = format!("{} / {} · 每 {} 秒切换", idx + 1, total, interval);
                last_info = info.clone();
                let w = w_ph.clone();
                // slint::Image 不是 Send，图片解码必须放在事件循环闭包里执行（与摄像头一致）
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        match slint::Image::load_from_path(std::path::Path::new(&path)) {
                            Ok(img) => {
                                ui.set_photo_img(img);
                                ui.set_photo_name(name.as_str().into());
                                ui.set_photo_info(info.as_str().into());
                                ui.set_photo_has(true);
                            }
                            Err(e) => {
                                eprintln!("photo load failed {path}: {e}");
                                ui.set_photo_has(false);
                                ui.set_photo_info(format!("图片无法加载：{name}").as_str().into());
                            }
                        }
                    }
                });
                idx = (idx + 1) % total;
                next_at = now + Duration::from_secs(interval);
            }
            std::thread::sleep(Duration::from_millis(400));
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
    let wph0 = ui.as_weak();
    let lt = last_touch.clone();
    ui.on_open_photos(move || {
        touch_now(&lt);
        if let Some(u) = wph0.upgrade() {
            u.set_page(5);
        }
    });

    let mapping: Arc<Mutex<Mapping>> = Arc::new(Mutex::new(Vec::new()));
    // 时间块迷你播放条当前控制实体（由 HA 轮询线程更新）
    let now_eid: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));

    // 设备 + 告警 + 门铃 轮询
    let wd = ui.as_weak();
    let client_poll = client.clone();
    let mapping_poll = mapping.clone();
    let now_eid_poll = now_eid.clone();
    let out_dev = outdoor_arc.clone();
    let cfg_dev = cfg_arc.clone();
    let home_dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let home_dirty_poll = home_dirty.clone();
    std::thread::spawn(move || {
        let mut last_tok_mtime = mtime(&token_file());
        let mut last_area_ts: i64 = 0;
        let mut areas: HashMap<String, EntityMeta> = HashMap::new();
        let mut last_events: HashMap<String, String> = HashMap::new();
        let mut last_dev_sig: Option<String> = None;
        let mut last_home_sig: Option<String> = None;
        let mut last_np_vol: Option<f32> = None;
        let mut last_ha_url = String::new();
        loop {
            // HA 地址变化：清空区域/状态缓存，立即按新地址重新加载
            let cur_ha_url = { cfg_dev.lock().unwrap().ha_url.clone() };
            if cur_ha_url != last_ha_url {
                last_ha_url = cur_ha_url;
                last_area_ts = 0;
                areas.clear();
                last_events.clear();
                last_dev_sig = None;
                last_home_sig = None;
                last_np_vol = None;
            }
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
                    // 首页快捷开关：按配置的 x*y 槽位取实体状态，内容变化才重建模型
                    let (home_ids, home_n) = {
                        let cfg = cfg_dev.lock().unwrap();
                        (cfg.home_switches.clone(), home_slot_count(&cfg))
                    };
                    let home_rows = build_home_switches(
                        &states,
                        &home_ids[..home_ids.len().min(home_n)],
                    );
                    let home_sig: String = home_rows
                        .iter()
                        .map(|s| format!("{}|{}|{}|{}\n", s.idx, s.name, s.on, s.ok))
                        .collect();
                    let force_home = home_dirty_poll.swap(false, std::sync::atomic::Ordering::Relaxed);
                    let home_changed = force_home || last_home_sig.as_deref() != Some(home_sig.as_str());
                    if home_changed {
                        last_home_sig = Some(home_sig);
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

                    // 室内外温湿度（室外来自天气源；室内按设置选择或自动筛选）
                    let (ot, oh) = out_dev.lock().unwrap().clone();
                    let (indoor_temp_pref, indoor_hum_pref) = {
                        let cfg = cfg_dev.lock().unwrap();
                        (
                            cfg.indoor_temp_entity.clone(),
                            cfg.indoor_humidity_entity.clone(),
                        )
                    };
                    let indoor = pick_indoor(&states, &areas, &indoor_temp_pref, &indoor_hum_pref);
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

                    // 时间块小爱音响播放条（没有播放/暂停状态时隐藏）
                    let now_media = find_clock_media(&states, &areas);
                    *now_eid_poll.lock().unwrap() = now_media
                        .as_ref()
                        .map(|m| m.eid.clone())
                        .unwrap_or_default();
                    let (
                        np_show,
                        np_title,
                        np_sub,
                        np_volume,
                        np_volume_val,
                        np_progress,
                        np_playing,
                    ) = match &now_media {
                        Some(m) => (
                            true,
                            m.title.clone(),
                            m.sub.clone(),
                            m.volume.clone(),
                            m.volume_val,
                            m.progress.unwrap_or(-1.0),
                            m.playing,
                        ),
                        None => (
                            false,
                            String::new(),
                            String::new(),
                            String::new(),
                            0.0,
                            -1.0,
                            false,
                        ),
                    };
                    // 音量条拖动时 Slint 已本地更新 np_volume_val；只有 HA 侧音量真变化时才覆盖，
                    // 避免 4 秒轮询在拖动中途把滑块拉回旧值。
                    let vol_changed = last_np_vol
                        .map(|v| (v - np_volume_val).abs() > 0.001)
                        .unwrap_or(true);
                    if np_show {
                        if vol_changed {
                            last_np_vol = Some(np_volume_val);
                        }
                    } else {
                        last_np_vol = None;
                    }

                    let status = format!("HA 已连接 · {} 更新", Local::now().format("%H:%M"));
                    let w = wd.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w.upgrade() {
                            if devs_changed {
                                ui.set_devs(ModelRc::new(VecModel::from(rows)));
                                ui.set_dev_count_text(cnt.as_str().into());
                                ui.set_dev_page_height(dev_page_h);
                            }
                            if home_changed {
                                ui.set_home_switches(ModelRc::new(VecModel::from(home_rows)));
                            }
                            ui.set_alarm_on(alarm_on);
                            ui.set_alarm_text(alarm_text.as_str().into());
                            ui.set_indoor_text(indoor_text.as_str().into());
                            ui.set_np_show(np_show);
                            ui.set_np_title(np_title.as_str().into());
                            ui.set_np_sub(np_sub.as_str().into());
                            ui.set_np_volume(np_volume.as_str().into());
                            if np_show && vol_changed {
                                ui.set_np_volume_val(np_volume_val);
                            }
                            ui.set_np_progress(np_progress);
                            ui.set_np_playing(np_playing);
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
                            ui.set_np_show(false);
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
    let res_visible_thread = res_visible.clone();
    std::thread::spawn(move || {
        let mut monitor = resmon::Monitor::new(resmon::load_hosts_from(&hosts_file()));
        let mut last_m = mtime(&hosts_file());
        let mut last_sig: Option<String> = None;
        loop {
            let was_visible = res_visible_thread.load(std::sync::atomic::Ordering::Relaxed);
            let now_m = mtime(&hosts_file());
            if now_m != last_m {
                monitor.set_hosts(resmon::load_hosts_from(&hosts_file()));
                last_m = now_m;
            }
            let rows = monitor.poll();
            let total = rows.len();
            let online = rows.iter().filter(|r| r.online).count();
            let status = if total == 0 {
                "未配置资源监控主机".to_string()
            } else {
                format!(
                    "资源 {} · {}/{} 在线",
                    Local::now().format("%H:%M"),
                    online,
                    total
                )
            };
            let status_bad = total > 0 && online < total;
            let sig = resmon::row_sig(&rows);
            let changed = last_sig.as_deref() != Some(sig.as_str());
            if changed {
                last_sig = Some(sig);
            }
            let w = wh.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    if changed {
                        // resmon::ResRow（纯数据）→ Slint ResRow（逐卡明细转模型），在 UI 线程完成
                        let model: Vec<ResRow> = rows
                            .into_iter()
                            .map(|d| ResRow {
                                name: d.name.as_str().into(),
                                cpu: d.cpu,
                                mem: d.mem,
                                disk: d.disk,
                                cpu_t: d.cpu_t.as_str().into(),
                                mem_t: d.mem_t.as_str().into(),
                                disk_t: d.disk_t.as_str().into(),
                                net_t: d.net_t.as_str().into(),
                                gpu_t: d.gpu_t.as_str().into(),
                                temp_t: d.temp_t.as_str().into(),
                                detail: d.detail.as_str().into(),
                                gpus: std::rc::Rc::new(VecModel::from(
                                    d.gpus
                                        .into_iter()
                                        .map(|x| -> slint::SharedString { x.as_str().into() })
                                        .collect::<Vec<_>>(),
                                ))
                                .into(),
                                online: d.online,
                                hot: d.hot,
                                cpu_hot: d.cpu_hot,
                                mem_hot: d.mem_hot,
                                disk_hot: d.disk_hot,
                                temp_hot: d.temp_hot,
                                stale: d.stale,
                                status_t: d.status_t.as_str().into(),
                            })
                            .collect();
                        ui.set_resources(ModelRc::new(VecModel::from(model)));
                    }
                    ui.set_resource_status_text(status.as_str().into());
                    ui.set_resource_status_bad(status_bad);
                }
            });
            // 页面隐藏时降频；休眠期间检测到切回资源页则提前唤醒立即刷新。
            let period = resmon::poll_interval(was_visible);
            let deadline = std::time::Instant::now() + period;
            loop {
                let now = std::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let remain = deadline.saturating_duration_since(now);
                std::thread::sleep(remain.min(Duration::from_millis(500)));
                let now_visible =
                    res_visible_thread.load(std::sync::atomic::Ordering::Relaxed);
                if now_visible && !was_visible {
                    break;
                }
            }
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
                let mut todo_items: Vec<TodoRow> = Vec::new();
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
                                todo_items.push(TodoRow {
                                    name: summary.as_str().into(),
                                    done,
                                });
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
                            ui.set_todo_items(ModelRc::new(VecModel::from(todo_items)));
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

    // 时间块迷你播放条控制（当前小爱音箱控制实体）
    let client_np = client.clone();
    let now_eid_cb = now_eid.clone();
    let lt = last_touch.clone();
    ui.on_np_ctl(move |action: i32| {
        touch_now(&lt);
        let eid = { now_eid_cb.lock().unwrap().clone() };
        if eid.is_empty() {
            return;
        }
        let svc = match action {
            0 => "media_previous_track",
            1 => "media_play_pause",
            2 => "media_next_track",
            _ => return,
        };
        let c = client_np.clone();
        std::thread::spawn(move || {
            let _ = c.lock().unwrap().call("media_player", svc, &eid);
        });
    });

    // 时间块音量条拖动结束：调用 media_player.volume_set 设置绝对音量（0..1）
    let client_nv = client.clone();
    let now_eid_nv = now_eid.clone();
    let lt = last_touch.clone();
    ui.on_np_volume_set(move |v: f32| {
        touch_now(&lt);
        let eid = { now_eid_nv.lock().unwrap().clone() };
        if eid.is_empty() {
            return;
        }
        let level = (v as f64).clamp(0.0, 1.0);
        let c = client_nv.clone();
        std::thread::spawn(move || {
            let _ = c.lock().unwrap().call_data(
                "media_player",
                "volume_set",
                serde_json::json!({ "entity_id": eid, "volume_level": level }),
            );
        });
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
                let base = cl.base.clone();
                for (i, e) in cams.iter().enumerate() {
                    let eid = e["entity_id"].as_str().unwrap_or("");
                    let name = e["attributes"]["friendly_name"].as_str().unwrap_or(eid).to_string();
                    if let Some(bytes) = cl.get_bytes(&format!("{base}/api/camera_proxy/{eid}")) {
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

    // 首页快捷开关：按槽位取配置实体并 toggle；先本地乐观翻转高亮，下一轮 HA 轮询校准
    let client_h = client.clone();
    let cfg_h = cfg_arc.clone();
    let lt = last_touch.clone();
    let wht = ui.as_weak();
    let home_dirty_cb = home_dirty.clone();
    ui.on_home_toggle(move |idx: i32| {
        touch_now(&lt);
        let eid = {
            let c = cfg_h.lock().unwrap();
            c.home_switches.get(idx as usize).cloned().unwrap_or_default()
        };
        let eid = eid.trim().to_string();
        let Some(dom) = eid.split('.').next() else { return };
        if !matches!(dom, "switch" | "input_boolean" | "light" | "fan" | "humidifier") {
            return;
        }
        // 乐观更新本地开关模型（无效/离线项不翻转）
        if let Some(u) = wht.upgrade() {
            let model = u.get_home_switches();
            let mut rows: Vec<HomeSwitchRow> = model.iter().collect();
            let mut changed = false;
            for r in rows.iter_mut() {
                if r.idx == idx && r.ok {
                    r.on = !r.on;
                    changed = true;
                    break;
                }
            }
            if changed {
                u.set_home_switches(ModelRc::new(VecModel::from(rows)));
                home_dirty_cb.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let dom = dom.to_string();
        let c = client_h.clone();
        std::thread::spawn(move || {
            let mut cl = c.lock().unwrap();
            let _ = cl.call(&dom, "toggle", &eid);
        });
    });

    let run_result = ui.run();
    #[cfg(feature = "kms")]
    if let Some(page) = crate::kms::take_restart_page() {
        use std::os::unix::process::CommandExt;
        if let Ok(exe) = std::env::current_exe() {
            let err = std::process::Command::new(exe)
                .env("SOLUNE_START_PAGE", page.to_string())
                .exec();
            eprintln!("solune: restart for display change failed: {err}");
        }
        std::process::exit(1);
    }
    run_result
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
        let p = tmp_cfg("alloff", Some(r#"{"pages":{"info":false,"devices":false,"resources":false,"life":false,"monitor":false,"photos":false}}"#));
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
        assert!(c.pages.info && c.pages.devices && c.pages.life && c.pages.monitor && c.pages.photos);
        assert!(!c.pages.resources);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cfg_next_page_cycles_enabled_only() {
        let p = tmp_cfg("cycle", Some(r#"{"pages":{"info":true,"devices":false,"resources":true,"life":false,"monitor":false,"photos":false}}"#));
        let c = load_cfg(&p);
        assert_eq!(c.next_page(0), 2);
        assert_eq!(c.next_page(2), 0);
        // 当前页被禁用时落到首个启用页
        assert_eq!(c.next_page(1), 0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn cfg_info_panel_allowlist_and_default() {
        let p = tmp_cfg("panel", Some(r#"{"info_panel":"todos"}"#));
        let c = load_cfg(&p);
        assert_eq!(c.info_panel, "todos");
        let p2 = tmp_cfg("panel_bad", Some(r#"{"info_panel":"evil"}"#));
        let c2 = load_cfg(&p2);
        assert_eq!(c2.info_panel, "switches");
        let p3 = tmp_cfg("panel_default", Some(r#"{}"#));
        let c3 = load_cfg(&p3);
        assert_eq!(c3.info_panel, "switches");
        assert_eq!(c3.info_panel_interval, 10);
        let p4 = tmp_cfg("panel_rotate", Some(r#"{"info_panel":"album","info_panel_interval":0}"#));
        let c4 = load_cfg(&p4);
        assert_eq!(c4.info_panel, "album");
        assert_eq!(c4.info_panel_interval, 3);
        let p5 = tmp_cfg("panel_notes_rotate", Some(r#"{"info_panel":"todo_notes","info_panel_interval":99999}"#));
        let c5 = load_cfg(&p5);
        assert_eq!(c5.info_panel, "todo_notes");
        assert_eq!(c5.info_panel_interval, 3600);
        for f in [p, p2, p3, p4, p5] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn photos_needed_for_album_page_or_home_panel() {
        let mut c = SoluneCfg::default();
        assert!(photos_needed(5, &c));
        assert!(!photos_needed(0, &c));
        c.info_panel = "album".to_string();
        assert!(photos_needed(0, &c));
        c.pages.photos = false;
        assert!(photos_needed(0, &c));
        assert!(!photos_needed(5, &c));
    }

    #[test]
    fn cfg_photos_page_and_album_fields() {
        let p = tmp_cfg(
            "photos",
            Some(r#"{"pages":{"info":true,"devices":false,"resources":false,"life":false,"monitor":false,"photos":true},"photo_dir":"  /tmp/album  ","photo_interval":0}"#),
        );
        let c = load_cfg(&p);
        assert!(c.pages.photos);
        assert_eq!(c.photo_dir, "/tmp/album");
        assert_eq!(c.photo_interval, 3);
        assert_eq!(c.next_page(0), 5);
        assert_eq!(c.next_page(5), 0);
        let p2 = tmp_cfg("photos_max", Some(r#"{"photo_interval":99999}"#));
        assert_eq!(load_cfg(&p2).photo_interval, 3600);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn cfg_display_fields_sanitize() {
        let mut c = SoluneCfg::default();
        c.rotation = 42;
        c.brightness = 250;
        c.screen_timeout = -5;
        c.resolution = " 1920X1080 ".into();
        let c = c.sanitize();
        assert_eq!(c.rotation, 0);
        assert_eq!(c.brightness, 100);
        assert_eq!(c.screen_timeout, 0);
        assert_eq!(c.resolution, "1920x1080");

        let mut c = SoluneCfg::default();
        c.rotation = 270;
        c.brightness = -3;
        c.screen_timeout = 999_999;
        c.resolution = "bogus".into();
        let c = c.sanitize();
        assert_eq!(c.rotation, 270);
        assert_eq!(c.brightness, 0);
        assert_eq!(c.screen_timeout, 86_400);
        assert_eq!(c.resolution, "");
    }

    #[test]
    fn valid_screen_accepts_connector_ids_and_rejects_junk() {
        assert!(valid_screen(""));            // 自动
        assert!(valid_screen("eDP-1"));
        assert!(valid_screen("HDMI-A-1"));
        assert!(valid_screen("DP-2"));
        assert!(valid_screen("VGA-1"));
        assert!(!valid_screen("eDP 1"));      // 空格
        assert!(!valid_screen("eDP1"));       // 无连字符
        assert!(!valid_screen("-1"));         // 无接口名
        assert!(!valid_screen("eDP-"));       // 无序号
        assert!(!valid_screen("a\"b-1"));     // 引号（JSON 注入）
        assert!(!valid_screen(&"x".repeat(40))); // 过长
    }

    #[test]
    fn cfg_screen_field_sanitize() {
        let mut c = SoluneCfg::default();
        c.screen = " HDMI-A-1 ".into();
        assert_eq!(c.sanitize().screen, "HDMI-A-1");
        let mut c = SoluneCfg::default();
        c.screen = "bogus no dash".into();
        assert_eq!(c.sanitize().screen, "");
        let mut c = SoluneCfg::default();
        c.screen = "eDP-1".into();
        assert_eq!(c.sanitize().screen, "eDP-1");
    }

    #[test]
    fn indoor_auto_prefers_living_room_and_same_device_humidity() {
        let s = |eid: &str, st: &str, name: &str, dc: &str, unit: &str| {
            json!({"entity_id": eid, "state": st, "attributes": {"friendly_name": name, "device_class": dc, "unit_of_measurement": unit}})
        };
        let states = vec![
            s("sensor.demo_temp", "22.5", "演示-客厅温度", "temperature", "°C"),
            s("sensor.demo_hum", "55", "演示-客厅湿度", "humidity", "%"),
            s("sensor.bad_temp", "unavailable", "净化器温度", "temperature", "°C"),
            s("sensor.bed_temp", "14.1", "卧室温度计", "temperature", "°C"),
            s("sensor.bed_hum", "67", "卧室湿度", "humidity", "%"),
            s("sensor.living_temp", "15.8", "客厅温度计", "temperature", "°C"),
            s("sensor.living_hum", "59", "客厅湿度", "humidity", "%"),
        ];
        let mut metas: HashMap<String, EntityMeta> = HashMap::new();
        let mut add = |eid: &str, area: &str, dev: &str| {
            metas.insert(
                eid.to_string(),
                EntityMeta {
                    area: area.to_string(),
                    device_id: dev.to_string(),
                    device_name: String::new(),
                    mac: String::new(),
                },
            );
        };
        add("sensor.demo_temp", "", "");
        add("sensor.demo_hum", "", "");
        add("sensor.bad_temp", "", "dev_purifier");
        add("sensor.bed_temp", "卧室", "dev_bed");
        add("sensor.bed_hum", "卧室", "dev_bed");
        add("sensor.living_temp", "客厅", "dev_living");
        add("sensor.living_hum", "客厅", "dev_living");
        let (t, h) = pick_indoor(&states, &metas, "", "").unwrap();
        assert_eq!(t, "15.8°C");
        assert_eq!(h, "59%");
        // 手动选卧室温度计，湿度自动跟随同一设备
        let (t, h) = pick_indoor(&states, &metas, "sensor.bed_temp", "").unwrap();
        assert_eq!(t, "14.1°C");
        assert_eq!(h, "67%");
        // 演示实体/不可用实体不作为自动候选；手动选无效则无室内显示
        assert!(pick_indoor(&states, &metas, "sensor.demo_temp", "").is_none());
        assert!(pick_indoor(&states, &metas, "sensor.bad_temp", "").is_none());
    }

    #[test]
    fn cfg_ha_url_sanitize_and_fallback() {
        let p = tmp_cfg("ha_url", Some(r#"{"ha_url":" http://192.0.2.20:8123/ "}"#));
        let c = load_cfg(&p);
        assert_eq!(c.ha_url, "http://192.0.2.20:8123");
        let p2 = tmp_cfg("ha_url_bad", Some(r#"{"ha_url":"ftp://x"}"#));
        let c2 = load_cfg(&p2);
        assert_eq!(c2.ha_url, default_ha_url());
        let p3 = tmp_cfg("ha_url_missing", Some(r#"{}"#));
        let c3 = load_cfg(&p3);
        assert_eq!(c3.ha_url, default_ha_url());
        let p4 = tmp_cfg("ha_url_q", Some(r#"{"ha_url":"http://x:8123/api?x=1"}"#));
        let c4 = load_cfg(&p4);
        assert_eq!(c4.ha_url, default_ha_url());
        for f in [p, p2, p3, p4] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn cfg_indoor_entities_sanitize() {
        let p = tmp_cfg(
            "indoor_cfg",
            Some(r#"{"indoor_temp_entity":" sensor.living_temp ","indoor_humidity_entity":"light.bad"}"#),
        );
        let c = load_cfg(&p);
        assert_eq!(c.indoor_temp_entity, "sensor.living_temp");
        assert_eq!(c.indoor_humidity_entity, "");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn list_photos_filters_extensions_and_recurses() {
        let base = std::env::temp_dir().join(format!("solune_album_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::create_dir_all(base.join(".hidden")).unwrap();
        for n in ["a.jpg", "b.PNG", "c.txt", "sub/d.webp", ".hidden/e.jpg"] {
            std::fs::write(base.join(n), b"x").unwrap();
        }
        let out = list_photos(base.to_str().unwrap());
        let names: Vec<String> = out
            .iter()
            .map(|p| std::path::Path::new(p).strip_prefix(&base).unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a.jpg".to_string(), "b.PNG".to_string(), "sub/d.webp".to_string()]);
        assert!(list_photos("").is_empty());
        let _ = std::fs::remove_dir_all(&base);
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

    #[test]
    fn clock_media_pairs_miot_control_with_dlna_title() {
        let states = vec![
            json!({"entity_id":"media_player.xiaomi_speaker_play_control","state":"playing","attributes":{"friendly_name":"Mi AI Speaker Pro Play Control","media_title":"","volume_level":0.3,"supported_features":4343357}}),
            json!({"entity_id":"media_player.living_room_speaker","state":"playing","attributes":{"friendly_name":"小爱音箱","media_title":"风云","media_artist":"","supported_features":508478}}),
            json!({"entity_id":"media_player.living_tv","state":"playing","attributes":{"friendly_name":"客厅电视","media_title":"轻音乐电台","supported_features":1}}),
        ];
        let mut metas: HashMap<String, EntityMeta> = HashMap::new();
        for eid in [
            "media_player.xiaomi_speaker_play_control",
            "media_player.living_room_speaker",
        ] {
            metas.insert(
                eid.to_string(),
                EntityMeta {
                    area: "客厅".to_string(),
                    device_id: "d_speaker".to_string(),
                    device_name: "小爱音箱".to_string(),
                    mac: "02:00:00:00:00:01".to_string(),
                },
            );
        }
        let m = find_clock_media(&states, &metas).unwrap();
        // 控制走支持暂停的 MIoT 实体，歌名取同一台音箱 DLNA 实体
        assert_eq!(m.eid.as_str(), "media_player.xiaomi_speaker_play_control");
        assert_eq!(m.title.as_str(), "风云");
        assert!(m.playing);
        assert_eq!(m.sub.as_str(), "播放中");
        assert_eq!(m.volume.as_str(), "音量 30%");
        assert!((m.volume_val - 0.3).abs() < 1e-6);

        // 暂停也显示；全部空闲/不可用/只剩电视时隐藏
        let mut paused = states.clone();
        paused[0]["state"] = json!("paused");
        paused[1]["state"] = json!("paused");
        paused[1]["attributes"]["media_duration"] = json!(200);
        paused[1]["attributes"]["media_position"] = json!(50);
        let m = find_clock_media(&paused, &metas).unwrap();
        assert!(!m.playing);
        assert!(m.sub.contains("已暂停"));
        assert!((m.progress.unwrap() - 0.25).abs() < 1e-6);

        let mut idle = states.clone();
        idle[0]["state"] = json!("idle");
        idle[1]["state"] = json!("idle");
        assert!(find_clock_media(&idle, &metas).is_none());
        idle[1]["state"] = json!("unavailable");
        assert!(find_clock_media(&idle, &metas).is_none());

        let tv_only = vec![json!({"entity_id":"media_player.living_tv","state":"playing","attributes":{"friendly_name":"客厅电视","media_title":"轻音乐电台","supported_features":1}})];
        assert!(find_clock_media(&tv_only, &HashMap::new()).is_none());
    }

    #[test]
    fn home_switches_map_slots_and_states() {
        let states = vec![
            json!({"entity_id":"switch.lamp","state":"on","attributes":{"friendly_name":"台灯"}}),
            json!({"entity_id":"light.desk","state":"off","attributes":{"friendly_name":"书桌灯"}}),
            json!({"entity_id":"fan.bedroom","state":"unavailable","attributes":{"friendly_name":"风扇"}}),
        ];
        let ids = vec![
            "switch.lamp".to_string(),
            "".to_string(),
            "fan.bedroom".to_string(),
            "switch.missing".to_string(),
            "light.desk".to_string(),
        ];
        let rows = build_home_switches(&states, &ids);
        // 未设置的空槽位不生成卡片，idx 保留原槽位下标
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].idx, 0);
        assert_eq!(rows[0].name.as_str(), "台灯"); // 显示实体 friendly_name
        assert!(rows[0].on && rows[0].ok);
        assert_eq!(rows[1].idx, 2);
        assert_eq!(rows[1].name.as_str(), "风扇");
        assert!(!rows[1].ok && !rows[1].on);
        assert_eq!(rows[2].idx, 3);
        assert_eq!(rows[2].name.as_str(), "switch.missing");
        assert!(!rows[2].ok);
        assert_eq!(rows[3].idx, 4);
        assert_eq!(rows[3].name.as_str(), "书桌灯");
        assert!(rows[3].ok && !rows[3].on);
        assert!(build_home_switches(&states, &["".to_string(), " ".to_string()]).is_empty());
    }

    #[test]
    fn home_switches_show_entity_name() {
        let states = vec![
            json!({"entity_id":"switch.kitchen","state":"off","attributes":{"friendly_name":"三控开关 厨房灯"}}),
            json!({"entity_id":"switch.balcony","state":"on","attributes":{"friendly_name":"三控开关 阳台灯"}}),
        ];
        let ids = vec!["switch.kitchen".to_string(), "switch.balcony".to_string()];
        let rows = build_home_switches(&states, &ids);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name.as_str(), "三控开关 厨房灯");
        assert_eq!(rows[1].name.as_str(), "三控开关 阳台灯");
    }

    #[test]
    fn home_grid_sanitizes_and_counts_slots() {
        let p = tmp_cfg(
            "home_grid",
            Some(r#"{"home_cols":3,"home_rows":4,"home_switches":["a","b","c","d","e","f","g","h"]}"#),
        );
        let c = load_cfg(&p);
        assert_eq!(c.home_cols, 3);
        assert_eq!(c.home_rows, 4);
        assert_eq!(home_slot_count(&c), 12);
        let _ = std::fs::remove_file(&p);

        let p2 = tmp_cfg("home_grid_default", Some(r#"{}"#));
        let c2 = load_cfg(&p2);
        assert_eq!((c2.home_cols, c2.home_rows), (2, 4));
        assert_eq!(home_slot_count(&c2), 8);
        let p3 = tmp_cfg("home_grid_max", Some(r#"{"home_cols":4,"home_rows":4}"#));
        let c3 = load_cfg(&p3);
        assert_eq!(home_slot_count(&c3), 16);
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_file(&p3);
    }

    #[test]
    fn countdown_rows_days_repeat_and_order() {
        use chrono::NaiveDate;
        let today = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        let items = vec![
            CountdownItem { name: "过去".into(), date: "2026-12-01".into(), repeat: false },
            CountdownItem { name: "元旦".into(), date: "2027-01-01".into(), repeat: false },
            CountdownItem { name: "今天".into(), date: "2026-12-19".into(), repeat: false },
            CountdownItem { name: "生日".into(), date: "1990-03-05".into(), repeat: true },
            CountdownItem { name: "坏日期".into(), date: "2026-13-40".into(), repeat: false },
        ];
        let rows = build_countdown_rows(&items, today);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].name.as_str(), "今天");
        assert_eq!(rows[0].remain_text.as_str(), "今天");
        assert_eq!(rows[0].days, 0);
        assert_eq!(rows[1].name.as_str(), "元旦");
        assert_eq!(rows[1].remain_text.as_str(), "还有 13 天");
        assert_eq!(rows[2].name.as_str(), "生日");
        assert!(rows[2].date_text.as_str().contains("每年"));
        assert!(rows[2].days > 0, "重复生日应落到下一个 03-05");
        assert_eq!(rows[3].name.as_str(), "过去");
        assert_eq!(rows[3].remain_text.as_str(), "已过 18 天");
        assert!(rows[3].days < 0);
    }

    #[test]
    fn screen_scale_from_xrandr() {
        let line = "Screen 0: minimum 8 x 8, current 2548 x 1365, maximum 32767 x 32767";
        assert_eq!(parse_xrandr_current(line), Some((2548, 1365)));
        assert_eq!(parse_xrandr_current("Screen 0: no resolution here"), None);
        // 设计基准 1366×768：16:9 屏缩放后逻辑尺寸仍为 1366×768
        assert!((ui_scale_for(1366, 768) - 1.0).abs() < 1e-6);
        assert!((ui_scale_for(1920, 1080) - (1920.0 / 1366.0)).abs() < 1e-6);
        assert!((ui_scale_for(2548, 1365) - (1365.0 / 768.0)).abs() < 1e-6);
        // 竖屏/窄屏取较小比例，保证逻辑尺寸不小于设计尺寸
        assert!((ui_scale_for(768, 1366) - (768.0 / 1366.0)).abs() < 1e-6);
    }

    #[test]
    fn cfg_weather_region_defaults_and_custom() {
        let p = tmp_cfg("weather_missing", None);
        let c = load_cfg(&p);
        assert_eq!(c.weather_city, "广州");
        assert!((c.weather_lat - 23.1294).abs() < 1e-6);
        assert!((c.weather_lon - 113.2644).abs() < 1e-6);

        let p2 = tmp_cfg(
            "weather_custom",
            Some(r#"{"weather_city":" 深圳 ","weather_lat":22.5431,"weather_lon":114.0579}"#),
        );
        let c2 = load_cfg(&p2);
        assert_eq!(c2.weather_city, "深圳");
        assert!((c2.weather_lat - 22.5431).abs() < 1e-6);
        assert!((c2.weather_lon - 114.0579).abs() < 1e-6);

        let p3 = tmp_cfg(
            "weather_bad",
            Some(r#"{"weather_city":"","weather_lat":999,"weather_lon":-999}"#),
        );
        let c3 = load_cfg(&p3);
        assert_eq!(c3.weather_city, "广州");
        assert!((c3.weather_lat - 23.1294).abs() < 1e-6);
        assert!((c3.weather_lon - 113.2644).abs() < 1e-6);
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_file(&p3);
    }

    #[test]
    fn device_grid_cycles_columns() {
        let states: Vec<serde_json::Value> = (0..6)
            .map(|i| {
                json!({"entity_id": format!("switch.s{i}"), "state": "off",
                       "attributes": {"friendly_name": format!("S{i}")}})
            })
            .collect();
        let rows = build_devs(&states, &HashMap::new(), &HashSet::new(), &HashSet::new()).0;
        let cols: Vec<i32> = rows
            .iter()
            .filter(|r| r.kind.as_str() != "h")
            .map(|r| r.col)
            .collect();
        assert_eq!(cols, vec![0, 1, 2, 3, 0, 1]);
    }

}
