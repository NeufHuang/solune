// settings.js — 昼夕 Solune 设置页纯逻辑（浏览器与 node 测试共用）
// 浏览器端由 index.html <script src> 引入；node 端 require 后跑单测。
(function (root, factory) {
  if (typeof module === 'object' && module.exports) { module.exports = factory(); }
  else { root.SoluneSettings = factory(); }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';
  var PAGE_KEYS = ['info', 'devices', 'resources', 'life', 'monitor', 'photos'];

  // 天气地区预置（名称 + 经纬度，坐标保留 4 位小数；设置页选项值 = 名称|纬度|经度）
  var WEATHER_CITIES = [
    { region: '直辖市', name: '北京', lat: 39.9042, lon: 116.4074 },
    { region: '直辖市', name: '上海', lat: 31.2304, lon: 121.4737 },
    { region: '直辖市', name: '天津', lat: 39.3434, lon: 117.3616 },
    { region: '直辖市', name: '重庆', lat: 29.563, lon: 106.5516 },
    { region: '广东', name: '广州', lat: 23.1294, lon: 113.2644 },
    { region: '广东', name: '深圳', lat: 22.5431, lon: 114.0579 },
    { region: '广东', name: '珠海', lat: 22.2707, lon: 113.5767 },
    { region: '广东', name: '佛山', lat: 23.0215, lon: 113.1214 },
    { region: '广东', name: '东莞', lat: 23.0207, lon: 113.7518 },
    { region: '广东', name: '中山', lat: 22.5176, lon: 113.3928 },
    { region: '广东', name: '惠州', lat: 23.1115, lon: 114.4161 },
    { region: '广东', name: '汕头', lat: 23.3541, lon: 116.682 },
    { region: '广东', name: '湛江', lat: 21.2707, lon: 110.3594 },
    { region: '浙江', name: '杭州', lat: 30.2741, lon: 120.1551 },
    { region: '浙江', name: '宁波', lat: 29.8683, lon: 121.544 },
    { region: '浙江', name: '温州', lat: 27.9938, lon: 120.6994 },
    { region: '江苏', name: '南京', lat: 32.0603, lon: 118.7969 },
    { region: '江苏', name: '苏州', lat: 31.2989, lon: 120.5853 },
    { region: '江苏', name: '无锡', lat: 31.4912, lon: 120.3119 },
    { region: '四川', name: '成都', lat: 30.5728, lon: 104.0668 },
    { region: '四川', name: '绵阳', lat: 31.4675, lon: 104.6796 },
    { region: '湖北', name: '武汉', lat: 30.5928, lon: 114.3055 },
    { region: '湖北', name: '宜昌', lat: 30.6919, lon: 111.2865 },
    { region: '湖南', name: '长沙', lat: 28.2282, lon: 112.9388 },
    { region: '河南', name: '郑州', lat: 34.7466, lon: 113.6254 },
    { region: '山东', name: '济南', lat: 36.6512, lon: 117.1201 },
    { region: '山东', name: '青岛', lat: 36.0671, lon: 120.3826 },
    { region: '河北', name: '石家庄', lat: 38.0428, lon: 114.5149 },
    { region: '山西', name: '太原', lat: 37.8706, lon: 112.5489 },
    { region: '陕西', name: '西安', lat: 34.3416, lon: 108.9398 },
    { region: '辽宁', name: '沈阳', lat: 41.8057, lon: 123.4315 },
    { region: '辽宁', name: '大连', lat: 38.914, lon: 121.6147 },
    { region: '吉林', name: '长春', lat: 43.8171, lon: 125.3235 },
    { region: '黑龙江', name: '哈尔滨', lat: 45.8038, lon: 126.5349 },
    { region: '安徽', name: '合肥', lat: 31.8206, lon: 117.2272 },
    { region: '福建', name: '福州', lat: 26.0745, lon: 119.2965 },
    { region: '福建', name: '厦门', lat: 24.4798, lon: 118.0894 },
    { region: '福建', name: '泉州', lat: 24.8741, lon: 118.6757 },
    { region: '江西', name: '南昌', lat: 28.682, lon: 115.8579 },
    { region: '广西', name: '南宁', lat: 22.817, lon: 108.3665 },
    { region: '广西', name: '桂林', lat: 25.2742, lon: 110.29 },
    { region: '海南', name: '海口', lat: 20.044, lon: 110.1999 },
    { region: '海南', name: '三亚', lat: 18.2528, lon: 109.5119 },
    { region: '云南', name: '昆明', lat: 25.0389, lon: 102.7183 },
    { region: '贵州', name: '贵阳', lat: 26.647, lon: 106.6302 },
    { region: '甘肃', name: '兰州', lat: 36.0611, lon: 103.8343 },
    { region: '青海', name: '西宁', lat: 36.6171, lon: 101.7782 },
    { region: '宁夏', name: '银川', lat: 38.4872, lon: 106.2309 },
    { region: '新疆', name: '乌鲁木齐', lat: 43.8256, lon: 87.6168 },
    { region: '西藏', name: '拉萨', lat: 29.652, lon: 91.1721 },
    { region: '内蒙古', name: '呼和浩特', lat: 40.8426, lon: 111.7492 },
    { region: '港澳台', name: '香港', lat: 22.3193, lon: 114.1694 },
    { region: '港澳台', name: '澳门', lat: 22.1987, lon: 113.5439 },
    { region: '港澳台', name: '台北', lat: 25.033, lon: 121.5654 }
  ];

  function findWeatherCity(name) {
    for (var i = 0; i < WEATHER_CITIES.length; i++) {
      if (WEATHER_CITIES[i].name === name) return WEATHER_CITIES[i];
    }
    return null;
  }
  function weatherOptionValue(c) {
    return c.name + '|' + c.lat + '|' + c.lon;
  }

  // 倒数日：过滤空名称/非法日期（YYYY-MM-DD），最多 12 条
  function validCountdownDate(s) {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(s)) return false;
    var y = parseInt(s.slice(0, 4), 10);
    var m = parseInt(s.slice(5, 7), 10);
    var d = parseInt(s.slice(8, 10), 10);
    if (m < 1 || m > 12 || d < 1) return false;
    var leap = (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
    var maxd = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m - 1];
    return d <= maxd;
  }
  function sanitizeCountdowns(list) {
    var out = [];
    (list || []).forEach(function (it) {
      if (!it) return;
      var name = String(it.name || '').trim().slice(0, 24);
      var date = String(it.date || '').trim();
      if (!name || !validCountdownDate(date)) return;
      out.push({ name: name, date: date, repeat: !!it.repeat });
    });
    return out.slice(0, 12);
  }

  // 配置页开关：缺失键默认 true；全关时强制 info（与 Rust sanitize 一致）
  function sanitizePages(p) {
    var out = {};
    var anyOn = false;
    PAGE_KEYS.forEach(function (k) {
      out[k] = (p && typeof p[k] === 'boolean') ? p[k] : (p ? p[k] !== false : true);
      out[k] = !!out[k];
      if (out[k]) anyOn = true;
    });
    if (!anyOn) out.info = true;
    return out;
  }

  // 用磁盘 favorites/hidden 初始化实体勾选状态。
  // 关键：隐藏实体初始为 show=false，置顶实体 fav=true —— 未交互的实体也能被 save 原样带回。
  function initEntState(ents, favorites, hidden) {
    var favSet = {}, hidSet = {}, st = {};
    (favorites || []).forEach(function (e) { favSet[e] = true; });
    (hidden || []).forEach(function (e) { hidSet[e] = true; });
    (ents || []).forEach(function (e) {
      var eid = e.entity_id;
      st[eid] = { show: !hidSet[eid], fav: !!favSet[eid] };
    });
    return st;
  }

  // 汇总保存名单：
  // - 当前实体列表里的：按 entState（用户改动或磁盘初始值）
  // - 不在当前实体列表里的磁盘条目（离线/被过滤设备）：原样保留，避免误删
  function collectLists(ents, entState, diskFav, diskHid) {
    var fav = [], hid = [], listed = {};
    (ents || []).forEach(function (e) {
      var eid = e.entity_id;
      listed[eid] = true;
      var s = entState[eid];
      if (!s) return; // 理论不可达：initEntState 已覆盖全部实体
      if (s.fav) fav.push(eid);
      if (!s.show) hid.push(eid);
    });
    (diskFav || []).forEach(function (e) { if (!listed[e] && fav.indexOf(e) < 0) fav.push(e); });
    (diskHid || []).forEach(function (e) { if (!listed[e] && hid.indexOf(e) < 0) hid.push(e); });
    return { favorites: fav, hidden: hid };
  }

  // ---- 资源监控主机（与后端 mjpeg_ui.py sanitize_hosts 规则一致）----
  // 两种数据源（Glances 已移除，2026-12-18）：
  //   http(s)://（含旧 beszel+http://） → 轻量 Agent solagent；beszel+ssh://host:port → beszel 官方 agent
  function deriveKind(u) {
    if (typeof u !== 'string') return '';
    if (u.indexOf('beszel+ssh://') === 0) return 'beszel_ssh';
    if (u.indexOf('beszel+http://') === 0) return 'agent';
    if (u.indexOf('http://') === 0 || u.indexOf('https://') === 0) return 'agent';
    return '';
  }
  // 编辑框显示的裸地址：agent 去 beszel+ 兼容前缀；beszel_ssh 去整个 scheme
  function bareAddr(u) {
    var k = deriveKind(u);
    if (k === 'agent') return u.indexOf('beszel+') === 0 ? u.slice('beszel+'.length) : u;
    if (k === 'beszel_ssh') return u.slice('beszel+ssh://'.length);
    return '';
  }
  function composeUrl(kind, bare) {
    bare = String(bare || '').trim();
    if (kind === 'beszel_ssh') return 'beszel+ssh://' + bare;
    return bare; // agent：http(s):// 原样（beszel+http 旧前缀被规范化）
  }
  // 首选屏幕：空（自动）或 DRM 连接器名 `接口-序号`（与 Rust/Python 同口径）
  function validScreen(s) {
    s = (s == null ? '' : String(s)).trim();
    if (s === '') return true;
    if (s.length > 32 || s.indexOf('-') < 0) return false;
    var i = s.lastIndexOf('-');
    var name = s.slice(0, i), idx = s.slice(i + 1);
    if (!name || !idx) return false;
    if (!/^[A-Za-z0-9-]+$/.test(name)) return false;
    return /^[0-9]+$/.test(idx);
  }

  function validHostUrl(u) {
    if (typeof u !== 'string') return false;
    if (!(u.indexOf('http://') === 0 || u.indexOf('https://') === 0 ||
          u.indexOf('beszel+http://') === 0 || u.indexOf('beszel+ssh://') === 0)) return false;
    if (u.length > 2048) return false;
    if (/[|\r\n\t ]/.test(u)) return false;
    for (var i = 0; i < u.length; i++) { if (u.charCodeAt(i) < 32) return false; }
    return true;
  }
  function validHostName(n) {
    if (typeof n !== 'string') return false;
    n = n.trim();
    return !!n && n.length <= 64 && !/[|\r\n]/.test(n);
  }
  // 返回错误文案或 null（合法）
  function validateHost(h) {
    var n = (h && typeof h.name === 'string') ? h.name.trim() : '';
    var u = (h && typeof h.url === 'string') ? h.url.trim() : '';
    if (!n) return '名称不能为空';
    if (!validHostName(n)) return '名称不能含 | 或换行（≤64字）';
    if (!u) return '地址不能为空';
    if (!validHostUrl(u)) return '地址须为 http(s)://（轻量Agent）或 beszel+ssh://host:port（Beszel官方），且不含空格/|';
    return null;
  }
  // 校验 + 按 url 去重保序
  function sanitizeHosts(lst) {
    var out = [], seen = {};
    (lst || []).forEach(function (h) {
      if (!h || typeof h !== 'object') return;
      var n = (typeof h.name === 'string') ? h.name.trim() : '';
      var u = (typeof h.url === 'string') ? h.url.trim() : '';
      if (!validHostName(n) || !validHostUrl(u)) return;
      if (seen[u]) return;
      seen[u] = true;
      out.push({ name: n, url: u });
    });
    return out;
  }
  function hostsToText(lst) {
    return (lst || []).map(function (h) { return h.name + '|' + h.url; }).join('\n') + ((lst && lst.length) ? '\n' : '');
  }
  function textToHosts(text) {
    var out = [];
    String(text || '').split('\n').forEach(function (line) {
      line = line.trim();
      if (!line || line.charAt(0) === '#') return;
      var i = line.indexOf('|');
      if (i < 0) return;
      var n = line.slice(0, i).trim(), u = line.slice(i + 1).trim();
      if (validHostName(n) && validHostUrl(u)) out.push({ name: n, url: u });
    });
    return out;
  }

  // ---- Task 3: 按设备分组实体 ----
  function groupByDevice(ents, devices) {
    var devMap = {};
    (devices || []).forEach(function (d) {
      devMap[d.device_id] = {
        device_id: d.device_id,
        name: d.name,
        ents: []
      };
    });
    var ungrouped = {
      device_id: null,
      name: '未关联设备',
      ents: []
    };
    (ents || []).forEach(function (ent) {
      if (ent.device_id && devMap[ent.device_id]) {
        devMap[ent.device_id].ents.push(ent);
      } else {
        ungrouped.ents.push(ent);
      }
    });
    var groups = [];
    // 按devices输入顺序输出设备组，过滤空组
    (devices || []).forEach(function (d) {
      var g = devMap[d.device_id];
      if (g.ents.length > 0) {
        groups.push(g);
      }
    });
    groups.push(ungrouped);
    return groups;
  }

  return {
    PAGE_KEYS: PAGE_KEYS,
    WEATHER_CITIES: WEATHER_CITIES,
    findWeatherCity: findWeatherCity,
    weatherOptionValue: weatherOptionValue,
    sanitizeCountdowns: sanitizeCountdowns,
    sanitizePages: sanitizePages,
    initEntState: initEntState,
    collectLists: collectLists,
    validateHost: validateHost,
    validScreen: validScreen,
    sanitizeHosts: sanitizeHosts,
    hostsToText: hostsToText,
    textToHosts: textToHosts,
    deriveKind: deriveKind,
    bareAddr: bareAddr,
    composeUrl: composeUrl,
    groupByDevice: groupByDevice,
  };
});
