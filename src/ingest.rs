//! Turns lines of JSON, as most programs can log them, into events.

use chrono::DateTime;
use logseam_engine::{Event, Value};
use serde_json::{Map, Value as Json};

/// Names under which programs commonly write the time.
const TIME_FIELDS: [&str; 4] = ["time", "timestamp", "ts", "@timestamp"];

const MAX_FIELDS: usize = 100;
const MAX_NAME: usize = 100;

/// Anything smaller must be seconds: as milliseconds, it would still be 1973.
const FIRST_MILLISECONDS: f64 = 1e11;

/// Beyond this, `f64` would round a whole number, so an id like that is kept as text.
const MAX_WHOLE: u64 = 1 << 53;

pub fn parse(line: &str, now: i64) -> Result<Event, String> {
    let json: Json = serde_json::from_str(line).map_err(|problem| format!("not valid JSON: {problem}"))?;
    let Json::Object(mut object) = json else {
        return Err("not a JSON object".into());
    };

    let time = match TIME_FIELDS.iter().find_map(|name| object.remove(*name)) {
        Some(time) => read_time(&time).ok_or_else(|| format!("can't read the time {time}"))?,
        None => now,
    };
    let mut fields = Vec::new();
    flatten("", object, &mut fields);
    if fields.is_empty() {
        return Err("has no fields".into());
    }
    if fields.len() > MAX_FIELDS {
        return Err(format!("has more than {MAX_FIELDS} fields"));
    }
    if fields.iter().any(|(name, _)| name.len() > MAX_NAME) {
        return Err(format!("has a field name with more than {MAX_NAME} letters"));
    }
    Ok(Event::new(time, fields))
}

fn read_time(time: &Json) -> Option<i64> {
    match time {
        Json::String(text) => DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|time| time.timestamp_millis()),
        Json::Number(number) => {
            let number = number.as_f64()?;
            Some(if number < FIRST_MILLISECONDS {
                number * 1000.0
            } else {
                number
            } as i64)
        }
        _ => None,
    }
}

/// `{"http": {"status": 200}}` becomes the field `http.status`.
fn flatten(prefix: &str, object: Map<String, Json>, fields: &mut Vec<(String, Value)>) {
    for (name, value) in object {
        // Other characters would have a meaning in a query.
        let name: String = name
            .chars()
            .map(|letter| {
                if letter.is_alphanumeric() || "_.-/@".contains(letter) {
                    letter
                } else {
                    '_'
                }
            })
            .collect();
        let name = format!("{prefix}{name}");
        let value = match value {
            Json::Object(inner) => {
                flatten(&format!("{name}."), inner, fields);
                continue;
            }
            Json::Null => continue,
            Json::String(text) => Value::Str(text),
            Json::Number(number) => {
                let is_exact = number.as_i64().is_none_or(|whole| whole.unsigned_abs() <= MAX_WHOLE)
                    && !number.is_u64()
                    || number.as_u64().is_some_and(|whole| whole <= MAX_WHOLE);
                match number.as_f64() {
                    Some(float) if is_exact => Value::Num(float),
                    _ => Value::Str(number.to_string()),
                }
            }
            other @ (Json::Bool(_) | Json::Array(_)) => Value::Str(other.to_string()),
        };
        fields.push((name, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_programs_write() {
        let line = r#"{"time": "2026-12-14T08:30:00.250+01:00", "level": "info", "ok": true, "gone": null,
            "http": {"status": 200, "path parts": ["a", 1]}, "id": 9007199254740993, "took": -1.5}"#;
        let event = parse(line, 0).unwrap();
        assert_eq!(event.time, 1_797_233_400_250);
        assert_eq!(
            event.fields(),
            [
                ("http.path_parts", Value::from("[\"a\",1]")),
                ("http.status", 200.0.into()),
                ("id", "9007199254740993".into()),
                ("level", "info".into()),
                ("ok", "true".into()),
                ("took", (-1.5).into()),
            ]
            .map(|(name, value)| (name.to_owned(), value))
        );
    }

    #[test]
    fn takes_seconds_milliseconds_or_now() {
        let time = |line| parse(line, 7).unwrap().time;
        assert_eq!(time(r#"{"ts": 1797233400.25, "a": 1}"#), 1_797_233_400_250);
        assert_eq!(time(r#"{"timestamp": 1797233400250, "a": 1}"#), 1_797_233_400_250);
        assert_eq!(time(r#"{"a": 1}"#), 7);
    }

    #[test]
    fn says_what_is_wrong() {
        let problem = |line| parse(line, 0).unwrap_err();
        assert!(problem("{oops").starts_with("not valid JSON"));
        assert_eq!(problem("[1]"), "not a JSON object");
        assert_eq!(
            problem(r#"{"time": "yesterday", "a": 1}"#),
            "can't read the time \"yesterday\""
        );
        assert_eq!(problem(r#"{"time": 5}"#), "has no fields");
        assert!(problem(&"[".repeat(100_000)).starts_with("not valid JSON"));
    }
}
