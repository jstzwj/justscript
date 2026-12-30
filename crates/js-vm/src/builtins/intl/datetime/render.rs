//! Turn a selected CLDR pattern into localized, typed date/time parts.
use super::*;
use data::DateData;
use pattern::Token;

pub(super) struct Renderer<'a> {
    d: &'a IntlData,
    table: &'a DateData,
    digits: [char; 10],
}

fn width(opt: &str, n: usize) -> &'static str {
    match opt {
        "long" => "wide",
        "short" => "abbreviated",
        "narrow" => "narrow",
        _ => match n {
            4 => "wide",
            5 => "narrow",
            _ => "abbreviated",
        },
    }
}

impl<'a> Renderer<'a> {
    pub(super) fn new(d: &'a IntlData, table: &'a DateData) -> Self {
        let digits =
            data::lookup(&format!("numbers/{}", d.get("numberingSystem"))).unwrap_or("0123456789");
        let mut chars = digits.chars();
        Self {
            d,
            table,
            digits: std::array::from_fn(|_| chars.next().unwrap()),
        }
    }
    fn localize(&self, s: &str) -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_digit() {
                    self.digits[c as usize - '0' as usize]
                } else {
                    c
                }
            })
            .collect()
    }
    fn num(&self, n: impl Into<i32>, pad: bool) -> String {
        let n = n.into();
        self.localize(&if pad {
            format!("{n:02}")
        } else {
            n.to_string()
        })
    }
    fn month(&self, f: &Fields, c: char, n: usize) -> String {
        let cal = self.d.get("calendar");
        let style = self.d.get("month");
        let code = f
            .code
            .get(1..3)
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(f.month);
        let leap = f.code.ends_with('L');
        let context = if c == 'L' { "stand-alone" } else { "format" };
        let name_width = width(style, n);
        let numeric = !matches!(style, "short" | "long" | "narrow") && n <= 2 && cal != "hebrew";
        let mut label = if numeric {
            self.num(code, n == 2 || style == "2-digit")
        } else {
            let month = if cal == "hebrew" && (leap || code >= 6) {
                code + 1
            } else {
                code
            };
            let suffix = if cal == "hebrew" && month == 7 && f.leap {
                "-yeartype-leap"
            } else {
                ""
            };
            self.table
                .find(&format!("months/{context}/{name_width}/{month}{suffix}"))
                .or_else(|| {
                    self.table
                        .find(&format!("months/format/{name_width}/{month}"))
                })
                .map(str::to_owned)
                .unwrap_or_else(|| self.num(code, false))
        };
        if leap && cal != "hebrew" {
            let key = if numeric {
                "monthPatterns/numeric/all/leap".to_owned()
            } else {
                format!("monthPatterns/{context}/{name_width}/leap")
            };
            if let Some(pattern) = self.table.find(&key) {
                label = pattern.replace("{0}", &label);
            }
        }
        label
    }
    fn era(&self, f: &Fields, n: usize) -> String {
        let cal = self.d.get("calendar");
        let index = match cal {
            "iso8601" | "gregory" | "roc" | "ethiopic" => usize::from(f.year > 0),
            "japanese" => match f.era.as_str() {
                "meiji" => 232,
                "taisho" => 233,
                "showa" => 234,
                "heisei" => 235,
                "reiwa" => 236,
                _ => usize::from(f.year > 0),
            },
            "coptic" => 1,
            s if s.starts_with("islamic-") => usize::from(f.year <= 0),
            _ => 0,
        };
        let style = match width(self.d.get("era"), n) {
            "wide" => "eraNames",
            "narrow" => "eraNarrow",
            _ => "eraAbbr",
        };
        self.table
            .find(&format!("eras/{style}/{index}"))
            .or_else(|| self.table.find(&format!("eras/eraAbbr/{index}")))
            .unwrap_or(&f.era)
            .to_owned()
    }
    fn period(&self, f: &Fields, c: char, n: usize) -> String {
        let ampm = if f.hour < 12 { "am" } else { "pm" };
        let mut name = ampm;
        if c == 'B' || c == 'b' {
            let locale = self.d.locale.split("-u-").next().unwrap();
            let lang = locale.split('-').next().unwrap();
            let rules = data::lookup(&format!("periods/{locale}"))
                .or_else(|| data::lookup(&format!("periods/{lang}")))
                .unwrap_or("");
            let t = u16::from(f.hour) * 60 + u16::from(f.minute);
            for rule in rules.split_whitespace() {
                let mut words = rule.split(',');
                let from = words.next().unwrap().parse::<u16>().unwrap();
                let to = words.next().unwrap().parse::<u16>().unwrap();
                let key = words.next().unwrap();
                let matched = if from == to {
                    t == from && f.second == 0 && f.ms == 0 && (c == 'b' || key != "midnight")
                } else if c == 'b' {
                    false
                } else if from < to {
                    from <= t && t < to
                } else {
                    t >= from || t < to
                };
                if matched {
                    name = key;
                    break;
                }
            }
        }
        let form = if c == 'a' {
            "abbreviated"
        } else {
            width(self.d.get("dayPeriod"), n)
        };
        self.table
            .find(&format!("dayPeriods/format/{form}/{name}"))
            .or_else(|| {
                self.table
                    .find(&format!("dayPeriods/format/abbreviated/{name}"))
            })
            .or_else(|| {
                self.table
                    .find(&format!("dayPeriods/format/abbreviated/{ampm}"))
            })
            .unwrap_or(ampm)
            .to_owned()
    }
    fn zone(&self, f: &Fields, n: usize) -> String {
        let option = self.d.get("timeZoneName");
        let long = option.starts_with("long") || option.is_empty() && n >= 4;
        let width = if long { "long" } else { "short" };
        let zone = self.d.get("timeZone");
        if !option.ends_with("Offset") {
            // Preserve the supplied IANA identifier for resolvedOptions,
            // using the CLDR alias only to look up the display name.
            let name = data::lookup(&format!("zoneName/{zone}")).unwrap_or(zone);
            let variant = if option.ends_with("Generic") {
                "generic"
            } else if f.daylight {
                "daylight"
            } else {
                "standard"
            };
            let key = format!("{width}/{variant}");
            if let Some(text) = self.table.find(&format!("tz/zone/{name}/{key}")) {
                return text.to_owned();
            }
            if let Some(meta) = data::lookup(&format!("meta/{name}")) {
                if let Some(text) = self.table.find(&format!("tz/metazone/{meta}/{key}")) {
                    return text.to_owned();
                }
            }
            if variant == "generic" && name.contains('/') && !name.starts_with("Etc/") {
                let city = self
                    .table
                    .find(&format!("tz/zone/{name}/exemplarCity"))
                    .map(str::to_owned)
                    .unwrap_or_else(|| name.rsplit('/').next().unwrap().replace('_', " "));
                return self.table.get("tz/regionFormat").replace("{0}", &city);
            }
        }
        if f.offset == 0 {
            return self.table.get("tz/gmtZeroFormat").to_owned();
        }
        let abs = f.offset.unsigned_abs();
        let pattern = self
            .table
            .get("tz/hourFormat")
            .split(';')
            .nth(usize::from(f.offset < 0))
            .unwrap_or(if f.offset < 0 { "-HH:mm" } else { "+HH:mm" });
        let hour = self.num((abs / 3600) as i32, long);
        let mut text = pattern.replace("HH", &hour).replace('H', &hour);
        if !long && abs % 3600 == 0 {
            if let Some((prefix, _)) = text.split_once("mm") {
                text = prefix.trim_end_matches([':', '.', '٫']).to_owned();
            }
        } else {
            text = text.replace("mm", &self.num((abs / 60 % 60) as i32, true));
            if abs % 60 != 0 {
                text.push(':');
                text.push_str(&self.num((abs % 60) as i32, true));
            }
        }
        self.table.get("tz/gmtFormat").replace("{0}", &text)
    }

    pub(super) fn render(&self, f: &Fields, tokens: &[Token]) -> Vec<Part> {
        let mut out: Vec<Part> = Vec::with_capacity(tokens.len());
        for token in tokens {
            let &Token::Field(c, n) = token else {
                if let Token::Text(text) = token {
                    if !text.is_empty() {
                        if let Some(p) = out.last_mut().filter(|p| p.kind == "literal") {
                            p.value.push_str(text);
                        } else {
                            out.push(Part::literal(text));
                        }
                    }
                }
                continue;
            };
            let pad = |k| self.d.get(k) == "2-digit" || n == 2;
            let (kind, text) = match c {
                'G' => ("era", self.era(f, n)),
                'y' | 'u' | 'Y' | 'r' => {
                    let related = c == 'r' || matches!(self.d.get("calendar"), "dangi" | "chinese");
                    let mut year = if related {
                        f.year
                    } else {
                        f.era_year.unwrap_or_else(|| {
                            if f.year <= 0 && self.d.get("calendar") == "iso8601" {
                                1 - f.year
                            } else {
                                f.year
                            }
                        })
                    };
                    if pad("year") {
                        year = year.rem_euclid(100);
                    }
                    (
                        if related { "relatedYear" } else { "year" },
                        self.num(year, pad("year")),
                    )
                }
                'U' => (
                    "yearName",
                    self.table
                        .get(&format!("cycle/{}", (f.year - 4).rem_euclid(60) + 1))
                        .into(),
                ),
                'M' | 'L' => ("month", self.month(f, c, n)),
                'd' => ("day", self.num(f.day, pad("day"))),
                'E' | 'e' | 'c' => {
                    let ctx = if c == 'c' { "stand-alone" } else { "format" };
                    let key =
                        ["sun", "mon", "tue", "wed", "thu", "fri", "sat"][f.weekday as usize % 7];
                    let form = width(self.d.get("weekday"), n);
                    (
                        "weekday",
                        self.table.get(&format!("days/{ctx}/{form}/{key}")).into(),
                    )
                }
                'H' | 'h' | 'k' | 'K' => {
                    let hour = match self.d.get("cycle") {
                        "h11" => f.hour % 12,
                        "h12" if f.hour % 12 == 0 => 12,
                        "h12" => f.hour % 12,
                        "h24" if f.hour == 0 => 24,
                        _ => f.hour,
                    };
                    ("hour", self.num(hour, pad("hour")))
                }
                'm' => ("minute", self.num(f.minute, pad("minute"))),
                's' => ("second", self.num(f.second, pad("second"))),
                'S' => (
                    "fractionalSecond",
                    self.localize(&format!("{:03}", f.ms)[..n.min(3)]),
                ),
                'a' | 'b' | 'B' => ("dayPeriod", self.period(f, c, n)),
                'z' | 'Z' | 'O' | 'v' | 'V' => ("timeZoneName", self.zone(f, n)),
                _ => ("literal", c.to_string().repeat(n)),
            };
            out.push(Part::new(kind, text));
        }
        out
    }
}
