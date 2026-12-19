// 农历 / 节气 / 节日 —— 内嵌查表算法，无第三方依赖。
// 农历数据表 1900-2100（标准 lunarInfo）。节气用 21 世纪通用日公式（误差 ±1 天）。

const LUNAR_INFO: [u32; 201] = [
    0x04bd8, 0x04ae0, 0x0a570, 0x054d5, 0x0d260, 0x0d950, 0x16554, 0x056a0, 0x09ad0, 0x055d2, // 1900-1909
    0x04ae0, 0x0a5b6, 0x0a4d0, 0x0d250, 0x1d255, 0x0b540, 0x0d6a0, 0x0ada2, 0x095b0, 0x14977, // 1910-1919
    0x04970, 0x0a4b0, 0x0b4b5, 0x06a50, 0x06d40, 0x1ab54, 0x02b60, 0x09570, 0x052f2, 0x04970, // 1920-1929
    0x06566, 0x0d4a0, 0x0ea50, 0x06e95, 0x05ad0, 0x02b60, 0x186e3, 0x092e0, 0x1c8d7, 0x0c950, // 1930-1939
    0x0d4a0, 0x1d8a6, 0x0b550, 0x056a0, 0x1a5b4, 0x025d0, 0x092d0, 0x0d2b2, 0x0a950, 0x0b557, // 1940-1949
    0x06ca0, 0x0b550, 0x15355, 0x04da0, 0x0a5b0, 0x14573, 0x052b0, 0x0a9a8, 0x0e950, 0x06aa0, // 1950-1959
    0x0aea6, 0x0ab50, 0x04b60, 0x0aae4, 0x0a570, 0x05260, 0x0f263, 0x0d950, 0x05b57, 0x056a0, // 1960-1969
    0x096d0, 0x04dd5, 0x04ad0, 0x0a4d0, 0x0d4d4, 0x0d250, 0x0d558, 0x0b540, 0x0b6a0, 0x195a6, // 1970-1979
    0x095b0, 0x049b0, 0x0a974, 0x0a4b0, 0x0b27a, 0x06a50, 0x06d40, 0x0af46, 0x0ab60, 0x09570, // 1980-1989
    0x04af5, 0x04970, 0x064b0, 0x074a3, 0x0ea50, 0x06b58, 0x05ac0, 0x0ab60, 0x096d5, 0x092e0, // 1990-1999
    0x0c960, 0x0d954, 0x0d4a0, 0x0da50, 0x07552, 0x056a0, 0x0abb7, 0x025d0, 0x092d0, 0x0cab5, // 2000-2009
    0x0a950, 0x0b4a0, 0x0baa4, 0x0ad50, 0x055d9, 0x04ba0, 0x0a5b0, 0x15176, 0x052b0, 0x0a930, // 2010-2019
    0x07954, 0x06aa0, 0x0ad50, 0x05b52, 0x04b60, 0x0a6e6, 0x0a4e0, 0x0d260, 0x0ea65, 0x0d530, // 2020-2029
    0x05aa0, 0x076a3, 0x096d0, 0x04afb, 0x04ad0, 0x0a4d0, 0x1d0b6, 0x0d250, 0x0d520, 0x0dd45, // 2030-2039
    0x0b5a0, 0x056d0, 0x055b2, 0x049b0, 0x0a577, 0x0a4b0, 0x0aa50, 0x1b255, 0x06d20, 0x0ada0, // 2040-2049
    0x14b63, 0x09370, 0x049f8, 0x04970, 0x064b0, 0x168a6, 0x0ea50, 0x06b20, 0x1a6c4, 0x0aae0, // 2050-2059
    0x0a2e0, 0x0d2e3, 0x0c960, 0x0d557, 0x0d4a0, 0x0da50, 0x05d55, 0x056a0, 0x0a6d0, 0x055d4, // 2060-2069
    0x052d0, 0x0a9b8, 0x0a950, 0x0b4a0, 0x0b6a6, 0x0ad50, 0x055a0, 0x0aba4, 0x0a5b0, 0x052b0, // 2070-2079
    0x0b273, 0x06930, 0x07337, 0x06aa0, 0x0ad50, 0x14b55, 0x04b60, 0x0a570, 0x054e4, 0x0d160, // 2080-2089
    0x0e968, 0x0d520, 0x0daa0, 0x16aa6, 0x056d0, 0x04ae0, 0x0a9d4, 0x0a2d0, 0x0d150, 0x0f252, // 2090-2099
    0x0d520, // 2100
];

fn leap_month(y: i32) -> u32 {
    if !(1900..=2100).contains(&y) { return 0; }
    LUNAR_INFO[(y - 1900) as usize] & 0xf
}
fn leap_days(y: i32) -> u32 {
    if leap_month(y) == 0 { return 0; }
    if LUNAR_INFO[(y - 1900) as usize] & 0x10000 != 0 { 30 } else { 29 }
}
fn month_days(y: i32, m: u32) -> u32 {
    if LUNAR_INFO[(y - 1900) as usize] & (0x10000 >> m) != 0 { 30 } else { 29 }
}
fn year_days(y: i32) -> u32 {
    let mut sum = 348;
    let mut i = 0x8000;
    while i > 0x8 {
        if LUNAR_INFO[(y - 1900) as usize] & i != 0 { sum += 1; }
        i >>= 1;
    }
    sum + leap_days(y)
}

const MONTH_CN: [&str; 12] = ["正", "二", "三", "四", "五", "六", "七", "八", "九", "十", "冬", "腊"];
const DAY_CN: [&str; 4] = ["初", "十", "廿", "三"];
const NUM_CN: [&str; 10] = ["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];

fn day_name(d: u32) -> String {
    if d == 10 { return "初十".into(); }
    if d == 20 { return "二十".into(); }
    if d == 30 { return "三十".into(); }
    let tens = ((d - 1) / 10) as usize;
    let ones = ((d - 1) % 10) as usize;
    format!("{}{}", DAY_CN[tens], NUM_CN[ones])
}

/// 公历 → 农历，返回 (农历年, 农历月 1-12, 农历日 1-30, 是否闰月)。范围外返回 None。
pub fn solar_to_lunar(y: i32, m: u32, d: u32) -> Option<(i32, u32, u32, bool)> {
    if !(1900..=2100).contains(&y) { return None; }
    use chrono::NaiveDate;
    let base = NaiveDate::from_ymd_opt(1900, 1, 31)?; // 农历 1900 正月初一
    let target = NaiveDate::from_ymd_opt(y, m, d)?;
    let mut offset = (target - base).num_days();
    if offset < 0 { return None; }
    let mut ly = 1900i32;
    loop {
        let yd = year_days(ly) as i64;
        if offset < yd { break; }
        offset -= yd;
        ly += 1;
        if ly > 2100 { return None; }
    }
    let leap = leap_month(ly);
    let mut is_leap = false;
    let mut lm = 1u32;
    loop {
        let md = if is_leap { leap_days(ly) as i64 } else { month_days(ly, lm) as i64 };
        if offset < md { break; }
        offset -= md;
        // 闰月排在同编号的常规月之后：先过常规月，再进入闰月，过后清掉闰标记
        if leap > 0 && lm == leap && !is_leap {
            is_leap = true;
        } else {
            is_leap = false;
            lm += 1;
        }
        if lm > 12 { return None; }
    }
    Some((ly, lm, (offset + 1) as u32, is_leap))
}

const TERMS: [(&str, f64); 24] = [
    ("小寒", 5.4055), ("大寒", 20.12), ("立春", 3.87), ("雨水", 18.73),
    ("惊蛰", 5.63), ("春分", 20.646), ("清明", 4.81), ("谷雨", 20.1),
    ("立夏", 5.52), ("小满", 21.04), ("芒种", 5.678), ("夏至", 21.37),
    ("小暑", 7.108), ("大暑", 22.83), ("立秋", 7.5), ("处暑", 23.13),
    ("白露", 7.646), ("秋分", 23.042), ("寒露", 8.318), ("霜降", 23.438),
    ("立冬", 7.438), ("小雪", 22.36), ("大雪", 7.18), ("冬至", 21.94),
];

/// 当天是否为某个节气，返回节气名。仅 2000-2099。
pub fn jieqi(y: i32, m: u32, d: u32) -> Option<&'static str> {
    if !(2000..=2099).contains(&y) { return None; }
    let yy = (y % 100) as f64;
    let leap = ((y % 100) / 4) as i32;
    let idxs = [2 * (m as usize - 1), 2 * (m as usize - 1) + 1];
    for &i in &idxs {
        let day = (yy * 0.2422 + TERMS[i].1) as i32 - leap;
        if day == d as i32 { return Some(TERMS[i].0); }
    }
    None
}

fn solar_festival(m: u32, d: u32) -> Option<&'static str> {
    Some(match (m, d) {
        (1, 1) => "元旦",
        (2, 14) => "情人节",
        (3, 8) => "妇女节",
        (5, 1) => "劳动节",
        (6, 1) => "儿童节",
        (9, 10) => "教师节",
        (10, 1) => "国庆节",
        (12, 25) => "圣诞节",
        _ => return None,
    })
}

fn lunar_festival(lm: u32, ld: u32, is_leap: bool, month_len: u32) -> Option<&'static str> {
    if is_leap { return None; }
    Some(match (lm, ld) {
        (1, 1) => "春节",
        (1, 15) => "元宵",
        (2, 2) => "龙抬头",
        (5, 5) => "端午",
        (7, 7) => "七夕",
        (7, 15) => "中元",
        (8, 15) => "中秋",
        (9, 9) => "重阳",
        (12, 8) => "腊八",
        (12, _) if ld == month_len => "除夕",
        _ => return None,
    })
}

/// 生成信息页显示的一行文字：农历 + 节气 + 节日。
pub fn describe(y: i32, m: u32, d: u32) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some((ly, lm, ld, is_leap)) = solar_to_lunar(y, m, d) {
        let mn = MONTH_CN[(lm - 1) as usize];
        let leap = if is_leap { "闰" } else { "" };
        parts.push(format!("农历{}{}月{}", leap, mn, day_name(ld)));
        // 除夕判断要用农历年（公历 1–2 月时农历年可能比公历年小 1），不能用公历年 y
        let mlen = if is_leap { leap_days(ly) } else { month_days(ly, lm) };
        if let Some(f) = lunar_festival(lm, ld, is_leap, mlen) { parts.push(f.into()); }
    }
    if let Some(j) = jieqi(y, m, d) { parts.push(j.into()); }
    if let Some(f) = solar_festival(m, d) { parts.push(f.into()); }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_festival_dates() {
        // 春节（农历正月初一）对应公历
        for &(y, m, d) in &[(2024, 2, 10), (2025, 1, 29), (2026, 2, 17)] {
            let (_, lm, ld, is_leap) = solar_to_lunar(y, m, d).unwrap();
            assert_eq!((lm, ld, is_leap), (1, 1, false), "{} 春节", y);
        }
    }

    #[test]
    fn mid_autumn_2026() {
        // 2026 中秋 = 农历八月十五 = 公历 9/25
        let (_, lm, ld, _) = solar_to_lunar(2026, 9, 25).unwrap();
        assert_eq!((lm, ld), (8, 15));
    }

    #[test]
    fn known_jieqi() {
        assert_eq!(jieqi(2026, 4, 5), Some("清明"));
        assert_eq!(jieqi(2026, 12, 22), Some("冬至"));
    }

    #[test]
    fn describe_contains_parts() {
        let s = describe(2026, 2, 17);
        assert!(s.contains("春节"), "got {}", s);
    }

    #[test]
    fn festivals_and_terms_shown() {
        // 除夕：2024/2026 春节前一天（跨公历年时曾误用公历年判断腊月天数）
        assert!(describe(2024, 2, 9).contains("除夕"), "2024 除夕: {} {:?}", describe(2024, 2, 9), solar_to_lunar(2024, 2, 9));
        assert!(describe(2026, 2, 16).contains("除夕"), "2026 除夕");
        assert!(describe(2026, 9, 25).contains("中秋"));
        assert!(describe(2026, 6, 19).contains("端午"));
        assert!(describe(2026, 10, 1).contains("国庆节"));
        assert!(describe(2026, 4, 5).contains("清明"));
        assert!(describe(2026, 12, 22).contains("冬至"));
    }

    #[test]
    fn leap_month_keeps_later_festivals() {
        // 2025 年闰六月：闰月之后的中秋仍应被识别为正常月份，且不显示「闰八月」
        let (_, m, d, leap) = solar_to_lunar(2025, 10, 6).unwrap();
        assert_eq!((m, d, leap), (8, 15, false));
        let s = describe(2025, 10, 6);
        assert!(s.contains("中秋"), "got {}", s);
        assert!(!s.contains("闰八"), "got {}", s);
        // 闰月本身仍应标记为闰月
        let (_, lm, ld, is_leap) = solar_to_lunar(2025, 7, 25).unwrap();
        assert!(is_leap, "2025-07-25 应为闰六月初一，got {},{}", lm, ld);
        assert_eq!((lm, ld), (6, 1));
    }
}
