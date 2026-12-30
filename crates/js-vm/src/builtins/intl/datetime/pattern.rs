//! CLDR date/time skeleton selection and pattern tokenization. Quoted
//! text (including doubled apostrophes) is never interpreted as a field.
use super::render::Renderer;
use super::*;
use data::DateData;

#[derive(Clone, Debug)]
pub(super) enum Token {
    Field(char, usize),
    Text(String),
}

impl Token {
    fn ch(&self) -> char {
        match self {
            Token::Field(c, _) => *c,
            _ => '\0',
        }
    }
}

fn tokenize(s: &str) -> Vec<Token> {
    let mut out = vec![];
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                text.push('\'');
            } else {
                quoted = !quoted;
            }
        } else if c.is_ascii_alphabetic() && !quoted {
            if !text.is_empty() {
                out.push(Token::Text(std::mem::take(&mut text)));
            }
            let mut n = 1;
            while chars.peek() == Some(&c) {
                chars.next();
                n += 1;
            }
            out.push(Token::Field(c, n));
        } else {
            // Normalize narrow non-breaking spaces before day periods
            // for web compatibility across CLDR versions.
            text.push(
                if c == '\u{202f}' && matches!(chars.peek(), Some('a' | 'b' | 'B')) {
                    ' '
                } else {
                    c
                },
            );
        }
    }
    if !text.is_empty() {
        out.push(Token::Text(text));
    }
    out
}

struct Selection {
    key: String,
    tokens: Vec<Token>,
}
fn available<'a>(table: &'a DateData, s: &str) -> Option<&'a str> {
    table.find(&format!("dateTimeFormats/availableFormats/{s}"))
}

fn date_pattern(d: &IntlData, table: &DateData) -> Selection {
    let style = d.get("dateStyle");
    if !style.is_empty() {
        let pattern = table.get(&format!("dateFormats/{style}"));
        let key = match style {
            "full" => "yMMMEd",
            "short" => "yMd",
            _ => "yMMMd",
        };
        return Selection {
            key: key.into(),
            tokens: tokenize(pattern),
        };
    }
    let opt = |k| !d.get(k).is_empty();
    let lunar = matches!(d.get("calendar"), "chinese" | "dangi");
    let era = opt("era") && !lunar;
    let mut key = String::new();
    if opt("year") {
        key.push('y');
    }
    if opt("month") {
        key.push_str(match d.get("month") {
            "long" | "short" | "narrow" => "MMM",
            _ => "M",
        });
    }
    if opt("weekday") {
        key.push('E');
    }
    if opt("day") {
        key.push('d');
    }
    let mut resolved = key.clone();
    if opt("year") && !matches!(d.get("calendar"), "gregory" | "iso8601") {
        resolved = resolved.replacen('y', "yyyy", 1);
    }
    if era {
        resolved.insert(0, 'G');
    }
    let wider = if d.get("month") == "long" {
        resolved.replace("MMM", "MMMM")
    } else {
        resolved.clone()
    };
    let value = available(table, &wider)
        .or_else(|| available(table, &resolved))
        .or_else(|| available(table, &key));
    let mut tokens = if let Some(pattern) = value {
        tokenize(pattern)
    } else {
        // For a partial skeleton not listed in CLDR use the locale's
        // field order and omit punctuation next to a missing component.
        let mut parts = vec![];
        let pattern = table.get("dateFormats/full");
        for token in tokenize(pattern) {
            let Token::Field(c, _) = token else { continue };
            let c = match c {
                'L' => 'M',
                'e' | 'c' => 'E',
                'r' | 'U' => 'y',
                c => c,
            };
            if key.contains(c) && !parts.iter().any(|t: &Token| t.ch() == c) {
                if !parts.is_empty() {
                    parts.push(Token::Text(" ".into()));
                }
                parts.push(Token::Field(c, 1));
            }
        }
        parts
    };
    if era && !tokens.iter().any(|t| t.ch() == 'G') {
        if !tokens.is_empty() {
            tokens.push(Token::Text(" ".into()));
        }
        tokens.push(Token::Field('G', 1));
    }
    if lunar {
        for token in &mut tokens {
            if let Token::Field('y', n) = token {
                *token = Token::Field('r', *n);
            }
        }
    }
    Selection { key, tokens }
}

fn time_pattern(d: &IntlData, table: &DateData) -> Selection {
    let style = d.get("timeStyle");
    let opt = |k| !d.get(k).is_empty();
    let hour = opt("hour") || !style.is_empty();
    let minute = opt("minute") || !style.is_empty();
    let second = opt("second") || (!style.is_empty() && style != "short");
    let h12 = matches!(d.get("cycle"), "h11" | "h12");
    let period = opt("dayPeriod") && (!hour || h12);
    let mut key = String::new();
    if period {
        key.push('B');
    }
    if hour {
        key.push(if h12 { 'h' } else { 'H' });
    }
    if minute {
        key.push('m');
    }
    if second {
        key.push('s');
    }
    let mut tokens = if style.is_empty() {
        vec![]
    } else {
        tokenize(table.get(&format!("timeFormats/{style}")))
    };
    let has_period = tokens.iter().any(|t| matches!(t.ch(), 'a' | 'b' | 'B'));
    if tokens.is_empty() || has_period != h12 {
        let base = available(table, &key).or_else(|| available(table, key.trim_start_matches('B')));
        tokens = if let Some(pattern) = base {
            tokenize(pattern)
        } else {
            let mut p = vec![];
            if hour {
                p.push(Token::Field(
                    if h12 { 'h' } else { 'H' },
                    if h12 { 1 } else { 2 },
                ));
            }
            if minute {
                if hour {
                    p.push(Token::Text(":".into()));
                }
                p.push(Token::Field('m', if hour || second { 2 } else { 1 }));
            }
            if second {
                if hour || minute {
                    p.push(Token::Text(":".into()));
                }
                p.push(Token::Field('s', if hour || minute { 2 } else { 1 }));
            }
            if period || hour && h12 {
                if !p.is_empty() {
                    p.push(Token::Text(" ".into()));
                }
                p.push(Token::Field(if period { 'B' } else { 'a' }, 1));
            }
            p
        };
    }
    if let Ok(n) = d.get("fractionalSecondDigits").parse() {
        if let Some(i) = tokens.iter().position(|t| t.ch() == 's') {
            let ns = d.get("numberingSystem");
            let numbers = data::numbers(&d.locale);
            let decimal = numbers.find(&format!("{ns}/decimal")).unwrap_or(
                if matches!(ns, "arab" | "arabext") {
                    "٫"
                } else {
                    "."
                },
            );
            tokens.insert(i + 1, Token::Text(decimal.into()));
            tokens.insert(i + 2, Token::Field('S', n));
        } else {
            tokens.push(Token::Field('S', n));
        }
    }
    if d.get("plain") == "true" {
        tokens.retain(|t| !matches!(t.ch(), 'z' | 'v' | 'O' | 'V' | 'Z'));
        if let Some(Token::Text(last)) = tokens.last_mut() {
            last.truncate(last.trim_end().len());
        }
    } else if (opt("timeZoneName") || matches!(style, "full" | "long"))
        && !tokens
            .iter()
            .any(|t| matches!(t.ch(), 'z' | 'v' | 'O' | 'V' | 'Z'))
    {
        if !tokens.is_empty() {
            tokens.push(Token::Text(" ".into()));
        }
        tokens.push(Token::Field('z', if style == "full" { 4 } else { 1 }));
    }
    Selection { key, tokens }
}

pub(super) fn resolve(d: &mut IntlData) {
    if !d.get("dateStyle").is_empty() || !d.get("timeStyle").is_empty() {
        return;
    }
    let table = data::dates(&d.locale, d.get("calendar"));
    let date = date_pattern(d, &table);
    let time = time_pattern(d, &table);
    for token in date.tokens.iter().chain(&time.tokens) {
        let Token::Field(c, 2) = token else { continue };
        let key = match c {
            'M' | 'L' => "month",
            'd' => "day",
            'H' | 'h' | 'k' | 'K' => "hour",
            'm' => "minute",
            's' => "second",
            _ => continue,
        };
        if let Some((_, value)) = d.options.iter_mut().find(|(k, _)| *k == key) {
            if value == "numeric" {
                *value = "2-digit".into();
            }
        }
    }
}

pub(super) fn format(d: &IntlData, first: &Fields, last: Option<&Fields>) -> Vec<Part> {
    let table = data::dates(&d.locale, d.get("calendar"));
    let renderer = Renderer::new(d, &table);
    let date = date_pattern(d, &table);
    let time = time_pattern(d, &table);
    let style = if !d.get("dateStyle").is_empty() {
        d.get("dateStyle")
    } else {
        match d.get("month") {
            "long" => "long",
            "short" => "medium",
            _ => "short",
        }
    };
    let glue = table
        .find(&format!("dateTimeFormats-atTime/standard/{style}"))
        .or_else(|| table.find(&format!("dateTimeFormats/{style}")))
        .unwrap_or("{1}, {0}");
    let compose = |date: Vec<Part>, time: Vec<Part>| {
        if date.is_empty() {
            return time;
        }
        if time.is_empty() {
            return date;
        }
        expand(glue, time, date, last.is_some())
    };
    let a = renderer.render(first, &date.tokens);
    let b = renderer.render(first, &time.tokens);
    let Some(end) = last else {
        return compose(a, b);
    };
    let c = renderer.render(end, &date.tokens);
    let e = renderer.render(end, &time.tokens);
    if a == c && b == e {
        return source(compose(a, b), "shared");
    }
    let fallback = table.get("dateTimeFormats/intervalFormats/intervalFormatFallback");
    if a == c {
        let times = interval(&renderer, &table, &time, first, end, b, e, fallback);
        return compose(source(a, "shared"), times);
    }
    if time.tokens.is_empty() {
        return interval(&renderer, &table, &date, first, end, a, c, fallback);
    }
    expand(
        fallback,
        source(compose(a, b), "startRange"),
        source(compose(c, e), "endRange"),
        true,
    )
}

fn source(items: Vec<Part>, source: &'static str) -> Vec<Part> {
    items.into_iter().map(|p| p.source(source)).collect()
}

fn expand(template: &str, zero: Vec<Part>, one: Vec<Part>, range: bool) -> Vec<Part> {
    let mut out = vec![];
    let mut args = [Some(zero), Some(one)];
    let mut rest = template;
    loop {
        let (literal, next) = rest.split_once('{').unwrap_or((rest, ""));
        if !literal.is_empty() {
            let text = literal
                .replace("''", "\0")
                .replace('\'', "")
                .replace('\0', "'");
            let p = Part::literal(text);
            out.push(if range { p.source("shared") } else { p });
        }
        let Some((slot, tail)) = next.split_once('}') else {
            break;
        };
        if let Some(parts) = args[usize::from(slot == "1")].take() {
            out.extend(parts);
        }
        rest = tail;
    }
    out
}

fn interval(
    renderer: &Renderer<'_>,
    table: &DateData,
    selection: &Selection,
    first: &Fields,
    end: &Fields,
    a: Vec<Part>,
    b: Vec<Part>,
    fallback: &str,
) -> Vec<Part> {
    let diff = if first.era != end.era {
        'G'
    } else if first.year != end.year {
        'y'
    } else if first.code != end.code {
        'M'
    } else if first.day != end.day {
        'd'
    } else if first.hour / 12 != end.hour / 12 && selection.key.contains('h') {
        'a'
    } else if first.hour != end.hour {
        if selection.key.contains('h') {
            'h'
        } else {
            'H'
        }
    } else if first.minute != end.minute {
        'm'
    } else if first.second != end.second {
        's'
    } else {
        'S'
    };
    let key = format!("dateTimeFormats/intervalFormats/{}/{diff}", selection.key);
    if let Some(pattern) = table.find(&key) {
        let tokens = tokenize(pattern);
        if let Some(parts) = interval_parts(renderer, &tokens, first, end, &a, &b) {
            return parts;
        }
    }
    expand(
        if fallback.is_empty() {
            "{0} – {1}"
        } else {
            fallback
        },
        source(a, "startRange"),
        source(b, "endRange"),
        true,
    )
}

/// A CLDR interval pattern has repeated fields for the endpoints. Fields
/// that occur only once and punctuation outside each group are shared.
fn interval_parts(
    renderer: &Renderer<'_>,
    tokens: &[Token],
    start: &Fields,
    end: &Fields,
    a: &[Part],
    b: &[Part],
) -> Option<Vec<Part>> {
    let mut seen = [false; 128];
    let mut repeated = [false; 128];
    let mut split = None;
    for (index, t) in tokens.iter().enumerate() {
        let c = t.ch() as usize;
        if c == 0 {
            continue;
        }
        if seen[c] {
            split.get_or_insert(index);
            repeated[c] = true;
        }
        seen[c] = true;
    }
    let split = split?;
    let first = tokens.iter().position(|t| repeated[t.ch() as usize])?;
    let mid = tokens[..split]
        .iter()
        .rposition(|t| repeated[t.ch() as usize])?;
    let last = tokens.iter().rposition(|t| repeated[t.ch() as usize])?;
    let mut parts = vec![];
    for (slice, value, tag) in [
        (&tokens[..first], start, "shared"),
        (&tokens[first..=mid], start, "startRange"),
        (&tokens[mid + 1..split], start, "shared"),
        (&tokens[split..=last], end, "endRange"),
        (&tokens[last + 1..], end, "shared"),
    ] {
        parts.extend(source(renderer.render(value, slice), tag));
    }
    // A skeleton may omit fractional seconds or a zone requested by the
    // caller. Never collapse an interval if doing so loses a field.
    for (sample, which) in [(a, "startRange"), (b, "endRange")] {
        for v in sample.iter().filter(|p| p.kind != "literal") {
            if !parts.iter().any(|p| {
                p.kind == v.kind
                    && (p.source == Some(which) || p.source == Some("shared"))
                    && p.value == v.value
            }) {
                return None;
            }
        }
    }
    Some(parts)
}
