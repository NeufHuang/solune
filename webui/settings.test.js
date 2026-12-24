// settings.js 纯逻辑单元测试（node，无需浏览器）
// 运行：node webui/settings.test.js
'use strict';
const assert = require('assert');
const S = require('./settings.js');

let pass = 0, fail = 0;
function t(name, fn) {
  try { fn(); console.log('ok   -', name); pass++; }
  catch (e) { console.log('FAIL -', name, '\n      ', e.message); fail++; }
}

// Critical #1 回归：磁盘已有 favorites/hidden，用户不碰任何实体就保存，名单不得被清空
t('initEntState 用磁盘名单初始化（隐藏实体显示为未勾选、置顶为星标）', () => {
  const ents = [
    { entity_id: 'light.a', name: 'A' },
    { entity_id: 'switch.b', name: 'B' },
    { entity_id: 'climate.c', name: 'C' },
  ];
  const st = S.initEntState(ents, ['light.a'], ['switch.b']);
  assert.deepStrictEqual(st['light.a'], { show: true, fav: true });
  assert.deepStrictEqual(st['switch.b'], { show: false, fav: false });
  assert.deepStrictEqual(st['climate.c'], { show: true, fav: false });
});

t('collectLists 未交互实体保留磁盘名单（不清空）', () => {
  const ents = [
    { entity_id: 'light.a' }, { entity_id: 'switch.b' }, { entity_id: 'climate.c' },
  ];
  const diskFav = ['light.a'], diskHid = ['switch.b'];
  const st = S.initEntState(ents, diskFav, diskHid);
  const out = S.collectLists(ents, st, diskFav, diskHid);
  assert.deepStrictEqual(out.favorites.slice().sort(), ['light.a']);
  assert.deepStrictEqual(out.hidden.slice().sort(), ['switch.b']);
});

t('collectLists 反映用户改动（取消勾选 climate.c → 进 hidden）', () => {
  const ents = [{ entity_id: 'light.a' }, { entity_id: 'switch.b' }, { entity_id: 'climate.c' }];
  const diskFav = ['light.a'], diskHid = ['switch.b'];
  const st = S.initEntState(ents, diskFav, diskHid);
  st['climate.c'].show = false; // 用户取消勾选
  const out = S.collectLists(ents, st, diskFav, diskHid);
  assert.deepStrictEqual(out.hidden.slice().sort(), ['climate.c', 'switch.b']);
  assert.deepStrictEqual(out.favorites.slice().sort(), ['light.a']);
});

t('collectLists 保留不在当前实体列表里的磁盘条目（离线设备不被误删）', () => {
  const ents = [{ entity_id: 'light.a' }];
  const diskFav = ['light.a', 'switch.offline'], diskHid = ['sensor.gone'];
  const st = S.initEntState(ents, diskFav, diskHid);
  const out = S.collectLists(ents, st, diskFav, diskHid);
  assert.ok(out.favorites.includes('switch.offline'), '离线置顶应保留');
  assert.ok(out.hidden.includes('sensor.gone'), '离线隐藏应保留');
});

t('collectLists 用户取消置顶 → 移出 favorites', () => {
  const ents = [{ entity_id: 'light.a' }, { entity_id: 'switch.b' }];
  const diskFav = ['light.a'], diskHid = [];
  const st = S.initEntState(ents, diskFav, diskHid);
  st['light.a'].fav = false; // 用户取消星标
  const out = S.collectLists(ents, st, diskFav, diskHid);
  assert.deepStrictEqual(out.favorites, []);
});

t('sanitizePages 缺失键默认 true，全关强制 info', () => {
  assert.deepStrictEqual(S.sanitizePages({}), { info: true, devices: true, resources: true, life: true, monitor: true, photos: true });
  const alloff = S.sanitizePages({ info: false, devices: false, resources: false, life: false, monitor: false, photos: false });
  assert.strictEqual(alloff.info, true, '全关时 info 兜底');
});

// ---- 资源监控主机纯逻辑 ----
t('validateHost 合法 http/https 返回 null', () => {
  assert.strictEqual(S.validateHost({ name: 'fnOS本机', url: 'http://127.0.0.1:61208' }), null);
  assert.strictEqual(S.validateHost({ name: 'NAS', url: 'https://nas:443' }), null);
});

t('validateHost 非法返回错误文案', () => {
  assert.ok(S.validateHost({ name: '', url: 'http://a' }), '空名应报错');
  assert.ok(S.validateHost({ name: 'a|b', url: 'http://a' }), '名含|应报错');
  assert.ok(S.validateHost({ name: 'A', url: 'javascript:alert(1)' }), 'javascript 应报错');
  assert.ok(S.validateHost({ name: 'A', url: 'file:///etc/passwd' }), 'file 应报错');
  assert.ok(S.validateHost({ name: 'A', url: 'http://b c' }), '含空格应报错');
  assert.ok(S.validateHost({ name: 'A', url: 'http://d|e' }), 'url含|应报错');
  assert.ok(S.validateHost({ name: 'A', url: 'ftp://x' }), '非http应报错');
  assert.ok(S.validateHost({ name: 'A', url: '' }), '空url应报错');
});

t('sanitizeHosts 去重保序 + 丢非法（与 python 端一致）', () => {
  const lst = [
    { name: 'A', url: 'http://a:61208' },
    { name: 'B', url: 'javascript:alert(1)' },
    { name: 'C', url: 'http://a:61208' }, // 重复 url
    { name: 'D', url: 'http://b c' },
    { name: 'E', url: 'http://d|e' },
    { name: 'F', url: 'https://ok:443' },
    { name: '  ', url: 'http://z' },
  ];
  assert.deepStrictEqual(S.sanitizeHosts(lst), [
    { name: 'A', url: 'http://a:61208' },
    { name: 'F', url: 'https://ok:443' },
  ]);
});

t('hostsToText / textToHosts 往返（跳 #/空/非法行）', () => {
  const hosts = [{ name: 'fnOS本机', url: 'http://127.0.0.1:61208' }, { name: 'NAS存储', url: 'http://127.0.0.1:61209' }];
  const text = S.hostsToText(hosts);
  assert.strictEqual(text, 'fnOS本机|http://127.0.0.1:61208\nNAS存储|http://127.0.0.1:61209\n');
  assert.deepStrictEqual(S.textToHosts(text), hosts);
  assert.deepStrictEqual(S.textToHosts('# c\n\nbadline\n空名|http://x\n|http://y\nOK|https://ok:443\n'),
    [{ name: '空名', url: 'http://x' }, { name: 'OK', url: 'https://ok:443' }]);
});

// ---- 数据源类型（Glances 已移除）：agent=http(s)/beszel+http，beszel_ssh=beszel+ssh ----
t('deriveKind 两类判定', () => {
  assert.strictEqual(S.deriveKind('http://a:61210'), 'agent');
  assert.strictEqual(S.deriveKind('https://a:61210'), 'agent');
  assert.strictEqual(S.deriveKind('beszel+http://a:61210'), 'agent');
  assert.strictEqual(S.deriveKind('beszel+ssh://nas:45676'), 'beszel_ssh');
  assert.strictEqual(S.deriveKind('beszel+ftp://x'), '');
  assert.strictEqual(S.deriveKind('ftp://x'), '');
});

t('validateHost 接受 beszel 两 scheme，拒绝其它 beszel+ 前缀', () => {
  assert.strictEqual(S.validateHost({ name: '轻量', url: 'beszel+http://192.0.2.10:61210' }), null);
  assert.strictEqual(S.validateHost({ name: '官方', url: 'beszel+ssh://192.0.2.10:45676' }), null);
  assert.strictEqual(S.validateHost({ name: 'agent', url: 'http://192.0.2.10:61210' }), null);
  assert.ok(S.validateHost({ name: 'X', url: 'beszel+ftp://x' }), 'beszel+ftp 应拒绝');
  assert.strictEqual(S.validateHost({ name: 'X', url: 'beszel+ssh://h:p' }), null, '前缀合法即过，端口格式交由 probe 校验');
});

t('bareAddr / composeUrl 往返（beszel+http 旧前缀归一化为 http）', () => {
  assert.strictEqual(S.bareAddr('http://a:61210'), 'http://a:61210');
  assert.strictEqual(S.bareAddr('beszel+http://a:61210'), 'http://a:61210');
  assert.strictEqual(S.bareAddr('beszel+ssh://nas:45676'), 'nas:45676');
  assert.strictEqual(S.composeUrl('agent', 'http://a:61210'), 'http://a:61210');
  assert.strictEqual(S.composeUrl('beszel_ssh', 'nas:45676'), 'beszel+ssh://nas:45676');
  const hosts = [
    { name: 'A', url: 'http://a:61210' },
    { name: 'B', url: 'beszel+ssh://c:45676' },
  ];
  hosts.forEach(function (h) {
    assert.strictEqual(S.composeUrl(S.deriveKind(h.url), S.bareAddr(h.url)), h.url, '往返 ' + h.url);
  });
  // 旧 beszel+http 行：保存一次后归一化为 http://（语义不变）
  assert.strictEqual(S.composeUrl(S.deriveKind('beszel+http://b:61210'), S.bareAddr('beszel+http://b:61210')), 'http://b:61210');
});

t('sanitizeHosts 保留 beszel scheme + 去重', () => {
  const lst = [
    { name: 'A', url: 'beszel+http://a:61210' },
    { name: 'B', url: 'beszel+ssh://a:61210' }, // 不同 scheme 不同 url，不去重
    { name: 'C', url: 'beszel+http://a:61210' }, // 重复
    { name: 'D', url: 'beszel+telnet://x' },
  ];
  assert.deepStrictEqual(S.sanitizeHosts(lst), [
    { name: 'A', url: 'beszel+http://a:61210' },
    { name: 'B', url: 'beszel+ssh://a:61210' },
  ]);
});

t('textToHosts 支持 beszel 行', () => {
  const text = '轻量机|beszel+http://1.2.3.4:61210\n官方机|beszel+ssh://1.2.3.4:45676\n';
  assert.deepStrictEqual(S.textToHosts(text), [
    { name: '轻量机', url: 'beszel+http://1.2.3.4:61210' },
    { name: '官方机', url: 'beszel+ssh://1.2.3.4:45676' },
  ]);
});

// ---- Task 3: groupByDevice 测试用例 ----
t('groupByDevice 空 devices 全部进未关联设备组', () => {
  const ents = [
    { entity_id: 'light.a', name: 'A', device_id: 'dev1' },
    { entity_id: 'switch.b', name: 'B', device_id: 'dev2' },
  ];
  const groups = S.groupByDevice(ents, []);
  assert.strictEqual(groups.length, 1);
  assert.strictEqual(groups[0].device_id, null);
  assert.strictEqual(groups[0].name, '未关联设备');
  assert.strictEqual(groups[0].ents.length, 2);
  assert.strictEqual(groups[0].ents[0].entity_id, 'light.a');
  assert.strictEqual(groups[0].ents[1].entity_id, 'switch.b');
});

t('groupByDevice 保序且实体对象引用不变', () => {
  const ent1 = { entity_id: 'light.a', name: 'A', device_id: 'dev1' };
  const ent2 = { entity_id: 'switch.b', name: 'B', device_id: 'dev2' };
  const ent3 = { entity_id: 'sensor.c', name: 'C', device_id: 'dev1' };
  const ents = [ent1, ent2, ent3];
  const devices = [
    { device_id: 'dev1', name: '设备1' },
    { device_id: 'dev2', name: '设备2' },
  ];
  const groups = S.groupByDevice(ents, devices);
  assert.strictEqual(groups.length, 3); // 设备1、设备2、未关联设备（这里没有）
  assert.strictEqual(groups[0].device_id, 'dev1');
  assert.strictEqual(groups[0].name, '设备1');
  assert.strictEqual(groups[0].ents.length, 2);
  assert.strictEqual(groups[0].ents[0], ent1); // 引用相同
  assert.strictEqual(groups[0].ents[1], ent3); // 引用相同
  assert.strictEqual(groups[1].device_id, 'dev2');
  assert.strictEqual(groups[1].name, '设备2');
  assert.strictEqual(groups[1].ents.length, 1);
  assert.strictEqual(groups[1].ents[0], ent2); // 引用相同
  assert.strictEqual(groups[2].device_id, null);
  assert.strictEqual(groups[2].ents.length, 0);
});

t('groupByDevice 归属组名取 devices 映射', () => {
  const ents = [
    { entity_id: 'light.a', name: 'A', device_id: 'dev1' },
    { entity_id: 'switch.b', name: 'B', device_id: 'dev3' }, // 不存在的device_id
    { entity_id: 'sensor.c', name: 'C' }, // 无device_id
  ];
  const devices = [
    { device_id: 'dev1', name: '客厅灯开关' },
    { device_id: 'dev2', name: '空调' },
  ];
  const groups = S.groupByDevice(ents, devices);
  assert.strictEqual(groups.length, 2);
  assert.strictEqual(groups[0].device_id, 'dev1');
  assert.strictEqual(groups[0].name, '客厅灯开关');
  assert.strictEqual(groups[0].ents.length, 1);
  assert.strictEqual(groups[1].device_id, null);
  assert.strictEqual(groups[1].name, '未关联设备');
  assert.strictEqual(groups[1].ents.length, 2); // dev3不存在 + 无device_id
  assert.strictEqual(groups[1].ents[0].entity_id, 'switch.b');
  assert.strictEqual(groups[1].ents[1].entity_id, 'sensor.c');
});

t('WEATHER_CITIES 预置合法且含默认广州', () => {
  assert.ok(S.WEATHER_CITIES.length > 20);
  const names = {};
  S.WEATHER_CITIES.forEach((c) => {
    assert.ok(c.region && c.name, '名称与分组不能为空');
    assert.ok(c.lat >= -90 && c.lat <= 90, c.name + ' 纬度越界');
    assert.ok(c.lon >= -180 && c.lon <= 180, c.name + ' 经度越界');
    assert.ok(!names[c.name], '城市重名: ' + c.name);
    names[c.name] = true;
  });
  const gz = S.findWeatherCity('广州');
  assert.ok(gz);
  assert.strictEqual(gz.lat, 23.1294);
  assert.strictEqual(gz.lon, 113.2644);
  assert.strictEqual(S.weatherOptionValue(gz), '广州|23.1294|113.2644');
  assert.strictEqual(S.findWeatherCity('不存在'), null);
});

t('sanitizeCountdowns 过滤空名/坏日期并保留每年标记', () => {
  const out = S.sanitizeCountdowns([
    { name: ' 生日 ', date: '2027-03-05', repeat: true },
    { name: '', date: '2027-01-01' },
    { name: '坏日期', date: '2027-13-40' },
    { name: '假期', date: '2027-10-01' },
    null,
  ]);
  assert.deepStrictEqual(out, [
    { name: '生日', date: '2027-03-05', repeat: true },
    { name: '假期', date: '2027-10-01', repeat: false },
  ]);
});

t('validScreen 接受连接器名/自动，拒绝空格与无序号', () => {
  assert.strictEqual(S.validScreen(''), true);
  assert.strictEqual(S.validScreen('eDP-1'), true);
  assert.strictEqual(S.validScreen('HDMI-A-1'), true);
  assert.strictEqual(S.validScreen('DP-2'), true);
  assert.strictEqual(S.validScreen('eDP 1'), false);
  assert.strictEqual(S.validScreen('eDP1'), false);
  assert.strictEqual(S.validScreen('-1'), false);
  assert.strictEqual(S.validScreen('eDP-'), false);
  assert.strictEqual(S.validScreen('a"b-1'), false);
  assert.strictEqual(S.validScreen('x'.repeat(40)), false);
});

console.log(`== settings.js test: pass=${pass} fail=${fail} ==`);
process.exit(fail === 0 ? 0 : 1);
