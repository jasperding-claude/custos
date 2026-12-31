//! 5 段 cron 表达式：分 时 日 月 星期。按指定时区计算。
use jiff::{
    Timestamp,
    civil::{Date, DateTime},
    tz::{AmbiguousOffset, TimeZone},
};

/// 每天的 0 点等时刻以位表示。日的第 32 位为每月最后一天。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// 日或星期以 `*` 开头时，两者须同时满足，否则满足任一即可。
    either: bool,
}

const LAST: u64 = 1 << 32;
const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
/// 闰年 2 月 29 日最长间隔 8 年。
const YEARS: i64 = 9;

struct Field {
    label: &'static str,
    low: u64,
    high: u64,
    names: &'static [&'static str],
}

impl Field {
    fn value(&self, s: &str) -> Result<u64, String> {
        let named = self.names.iter().position(|n| n.eq_ignore_ascii_case(s));
        let n = match named {
            Some(i) => i as u64 + self.low,
            None if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                s.parse().unwrap_or(u64::MAX)
            }
            None => return Err(format!("{}无法识别“{s}”", self.label)),
        };
        if !(self.low..=self.high).contains(&n) {
            return Err(format!(
                "{}须在 {} 到 {} 之间",
                self.label, self.low, self.high
            ));
        }
        Ok(n)
    }

    fn parse(&self, text: &str) -> Result<u64, String> {
        let mut bits = 0;
        for part in text.split(',') {
            if self.label == "日" && part.eq_ignore_ascii_case("L") {
                bits |= LAST;
                continue;
            }
            let (range, step) = match part.split_once('/') {
                Some((r, s)) => {
                    let n = s
                        .parse::<u64>()
                        .ok()
                        .filter(|n| (1..=self.high).contains(n));
                    (
                        r,
                        Some(n.ok_or_else(|| format!("{}的间隔“{s}”不正确", self.label))?),
                    )
                }
                None => (part, None),
            };
            let (from, to) = if range == "*" {
                // 星期的 7 与 0 相同，不重复计入。
                (
                    self.low,
                    self.high
                        .min(self.low + 59)
                        .min(if self.label == "星期" { 6 } else { 59 }),
                )
            } else if let Some((a, b)) = range.split_once('-') {
                (self.value(a)?, self.value(b)?)
            } else {
                let n = self.value(range)?;
                (n, if step.is_some() { self.high } else { n })
            };
            if from > to {
                return Err(format!("{}的范围“{range}”起点大于终点", self.label));
            }
            for n in (from..=to).step_by(step.unwrap_or(1) as usize) {
                bits |= 1 << n;
            }
        }
        Ok(bits)
    }
}

pub(super) fn zone(name: &str) -> Result<TimeZone, String> {
    TimeZone::get(name).map_err(|_| format!("时区“{name}”不存在"))
}

/// 本机时区的名称。无法识别时使用 UTC。
pub(super) fn local_zone() -> String {
    let zone = TimeZone::system();
    let name = zone.iana_name().filter(|n| TimeZone::get(n).is_ok());
    name.unwrap_or("UTC").to_owned()
}

impl Cron {
    pub fn parse(text: &str) -> Result<Self, String> {
        let parts: Vec<_> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = parts[..] else {
            return Err("时间规则须为 5 段：分 时 日 月 星期".into());
        };
        let field = |label, low, high, names| Field {
            label,
            low,
            high,
            names,
        };
        let mut weekdays = field("星期", 0, 7, &WEEKDAYS).parse(weekday)?;
        if weekdays & 1 << 7 != 0 {
            weekdays = weekdays & !(1 << 7) | 1;
        }
        let cron = Self {
            minutes: field("分", 0, 59, &[]).parse(minute)?,
            hours: field("时", 0, 23, &[]).parse(hour)?,
            days: field("日", 1, 31, &[]).parse(day)?,
            months: field("月", 1, 12, &MONTHS).parse(month)?,
            weekdays,
            either: !day.starts_with('*') && !weekday.starts_with('*'),
        };
        // 例如 2 月 30 日。
        let start = Timestamp::UNIX_EPOCH;
        if cron.after(start, &TimeZone::UTC).is_none() {
            return Err("该规则不会有任何执行时间".into());
        }
        Ok(cron)
    }

    fn matches(&self, date: Date) -> bool {
        if self.months & 1 << date.month() == 0 {
            return false;
        }
        let last = date.day() == date.days_in_month() && self.days & LAST != 0;
        let day = last || self.days & 1 << date.day() != 0;
        let weekday = self.weekdays & 1 << date.weekday().to_sunday_zero_offset() != 0;
        if self.either {
            day || weekday
        } else {
            day && weekday
        }
    }

    /// 严格晚于 `from` 的首个执行时间。
    pub fn after(&self, from: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let start = zone.to_datetime(from).date();
        // 时区切换可能使当地日期回退，从前一天开始查找。
        let mut date = start.yesterday().unwrap_or(start);
        let end = start.saturating_add(jiff::Span::new().years(YEARS));
        while date <= end {
            if self.matches(date) {
                let mut best: Option<Timestamp> = None;
                for hour in (0..24).filter(|h| self.hours & 1 << h != 0) {
                    for minute in (0..60).filter(|m| self.minutes & 1 << m != 0) {
                        let at = resolve(date.at(hour, minute, 0, 0), zone)?;
                        if at > from {
                            best = Some(best.map_or(at, |b| b.min(at)));
                            break;
                        }
                    }
                    if best.is_some() {
                        break;
                    }
                }
                if best.is_some() {
                    return best;
                }
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    pub fn describe(&self) -> String {
        format!("{}{}", self.describe_date(), self.describe_time())
    }

    fn describe_date(&self) -> String {
        let list = |bits: u64, high: u64, f: &dyn Fn(u64) -> String| {
            let found = (0..=high).filter(|n| bits & 1 << n != 0);
            found.map(f).collect::<Vec<_>>().join("、")
        };
        let mut text = String::new();
        if self.months != 0b1_1111_1111_1110 {
            text = format!("{} 月", list(self.months, 12, &|n| n.to_string()));
        }
        let every_day = self.days & 0xffff_fffe == 0xffff_fffe;
        let every_weekday = self.weekdays == 0x7f;
        let days = {
            let numbers = list(self.days & !LAST, 31, &|n| n.to_string());
            match (numbers.is_empty(), self.days & LAST != 0) {
                (true, _) => "最后一天".into(),
                (false, true) => format!("{numbers} 日和最后一天"),
                (false, false) => format!("{numbers} 日"),
            }
        };
        let prefix = if text.is_empty() { "每月 " } else { "的 " };
        const NAMES: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];
        let weekdays = if self.weekdays == 0b011_1110 {
            "周一至周五".into()
        } else {
            list(self.weekdays, 6, &|n| format!("周{}", NAMES[n as usize]))
        };
        text += &match (every_day, every_weekday) {
            (true, true) if text.is_empty() => "每天".into(),
            (true, true) => "的每天".into(),
            (true, false) if text.is_empty() => format!("每逢{weekdays}"),
            (true, false) => format!("的{weekdays}"),
            (false, true) => format!("{prefix}{days}"),
            (false, false) if self.either => format!("{prefix}{days}，以及{weekdays}"),
            (false, false) => format!("{prefix}{days}且为{weekdays}"),
        };
        text
    }

    fn describe_time(&self) -> String {
        let hours: Vec<_> = (0..24u64).filter(|h| self.hours & 1 << h != 0).collect();
        let minutes: Vec<_> = (0..60u64).filter(|m| self.minutes & 1 << m != 0).collect();
        // 均匀分布且能整除时，写成每隔多久。
        let step = |values: &[u64], total: u64| {
            let n = values.len() as u64;
            (n > 1
                && total.is_multiple_of(n)
                && values.iter().zip(0..).all(|(v, i)| *v == i * (total / n)))
            .then_some(total / n)
        };
        let join = |v: &[u64]| {
            let items: Vec<_> = v.iter().map(u64::to_string).collect();
            items.join("、")
        };
        if hours.len() * minutes.len() <= 6 {
            let times: Vec<_> = hours
                .iter()
                .flat_map(|h| minutes.iter().map(move |m| format!("{h:02}:{m:02}")))
                .collect();
            return format!(" {}", times.join("、"));
        }
        let minute = match step(&minutes, 60) {
            Some(1) => "每分钟".into(),
            Some(n) => format!("每 {n} 分钟"),
            None => format!("第 {} 分", join(&minutes)),
        };
        match step(&hours, 24) {
            Some(1) if minutes.len() == 1 => format!("每小时{minute}"),
            Some(1) => minute,
            Some(n) => format!("每 {n} 小时的{minute}"),
            None => format!(" {} 时内{minute}", join(&hours)),
        }
    }
}

/// 当地时间对应的时刻。夏令时跳过的时刻取跳变后的第一个时刻，重复的取第一次。
fn resolve(at: DateTime, zone: &TimeZone) -> Option<Timestamp> {
    let ambiguous = zone.to_ambiguous_timestamp(at);
    match ambiguous.offset() {
        AmbiguousOffset::Unambiguous { offset } => offset.to_timestamp(at).ok(),
        AmbiguousOffset::Fold { before, .. } => before.to_timestamp(at).ok(),
        AmbiguousOffset::Gap { after, .. } => {
            let earlier = after.to_timestamp(at).ok()?;
            zone.following(earlier).next().map(|t| t.timestamp())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    type Test = Result<(), Box<dyn std::error::Error>>;

    fn next(cron: &str, name: &str, from: &str, n: usize) -> Result<Vec<String>, String> {
        let (cron, zone) = (Cron::parse(cron)?, zone(name)?);
        let mut at: Timestamp = from.parse().map_err(|_| "from")?;
        let mut all = vec![];
        for _ in 0..n {
            at = cron.after(at, &zone).ok_or("none")?;
            let local = at.to_zoned_datetime(zone.clone());
            all.push(local.strftime("%m-%d %H:%M%:z").to_string());
        }
        Ok(all)
    }

    #[test]
    fn rules() -> Test {
        let from = "2026-12-30T10:00:00Z";
        let zone = "Asia/Shanghai";
        for (cron, expected) in [
            ("0 2 * * *", ["12-31 02:00", "01-01 02:00", "01-02 02:00"]),
            // 严格晚于起点。
            ("0 18 * * *", ["12-31 18:00", "01-01 18:00", "01-02 18:00"]),
            (
                "30 1 * * 1,SUN",
                ["01-03 01:30", "01-04 01:30", "01-10 01:30"],
            ),
            ("0 0 L * *", ["12-31 00:00", "01-31 00:00", "02-28 00:00"]),
            ("0 0 31 * *", ["12-31 00:00", "01-31 00:00", "03-31 00:00"]),
            ("0 0 29 2 *", ["02-29 00:00", "02-29 00:00", "02-29 00:00"]),
            ("0 0 1 * 7", ["01-01 00:00", "01-03 00:00", "01-10 00:00"]),
            (
                "0 0 */10 * FRI",
                ["01-01 00:00", "05-21 00:00", "06-11 00:00"],
            ),
            (
                "*/20 8-9 * jan mon-fri",
                ["01-01 08:00", "01-01 08:20", "01-01 08:40"],
            ),
        ] {
            let found = next(cron, zone, from, 3)?;
            assert_eq!(found, expected.map(|e| format!("{e}+08:00")), "{cron}");
        }
        Ok(())
    }

    #[test]
    fn daylight_saving() -> Test {
        let ny = "America/New_York";
        // 3 月 8 日 02:00 跳到 03:00，跳过的时刻顺延，且同时落在其中的只执行一次。
        assert_eq!(
            next("30 2 * * *", ny, "2026-03-07T12:00:00Z", 2)?,
            ["03-08 03:00-04:00", "03-09 02:30-04:00"]
        );
        assert_eq!(
            next("*/30 1-3 * * *", ny, "2026-03-08T06:00:00Z", 4)?,
            [
                "03-08 01:30-05:00",
                "03-08 03:00-04:00",
                "03-08 03:30-04:00",
                "03-09 01:00-04:00"
            ]
        );
        // 11 月 1 日 01:00 至 02:00 重复，只取第一次。
        assert_eq!(
            next("30 1 * * *", ny, "2026-10-31T12:00:00Z", 2)?,
            ["11-01 01:30-04:00", "11-02 01:30-05:00"]
        );
        // 起点在第二次重复之内。
        assert_eq!(
            next("*/30 * * * *", ny, "2026-11-01T06:10:00Z", 2)?,
            ["11-01 02:00-05:00", "11-01 02:30-05:00"]
        );
        // 午夜跳变，以及跨过整天的时区调整。
        assert_eq!(
            next("0 0 * * *", "America/Santiago", "2026-09-05T12:00:00Z", 1)?,
            ["09-06 01:00-03:00"]
        );
        assert_eq!(
            next("0 12 * * *", "Pacific/Apia", "2011-12-29T23:00:00Z", 1)?,
            ["12-31 00:00+14:00"]
        );
        Ok(())
    }

    #[test]
    fn invalid() {
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "a * * * *",
            "* L * * *",
            "0 0 30 2 *",
            "1, * * * *",
            "- * * * *",
            "+1 * * * *",
            "99999999999999999999 * * * *",
        ] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
        assert!(zone("Mars/Base").is_err() && zone("").is_err() && zone("../x").is_err());
        assert!(zone(&local_zone()).is_ok());
    }

    #[test]
    fn descriptions() -> Test {
        for (cron, text) in [
            ("30 2 * * *", "每天 02:30"),
            ("0 2,14 * * *", "每天 02:00、14:00"),
            ("0 3 * * 0", "每逢周日 03:00"),
            ("0 3 * * 1-5", "每逢周一至周五 03:00"),
            ("0 3 1,15 * *", "每月 1、15 日 03:00"),
            ("0 3 L * *", "每月 最后一天 03:00"),
            ("0 3 1 1,7 *", "1、7 月的 1 日 03:00"),
            ("0 3 1 * 1", "每月 1 日，以及周一 03:00"),
            ("*/5 * * * *", "每天每 5 分钟"),
            ("15 * * * *", "每天每小时第 15 分"),
            ("0 */3 * * *", "每天每 3 小时的第 0 分"),
        ] {
            assert_eq!(Cron::parse(cron)?.describe(), text, "{cron}");
        }
        Ok(())
    }
}
