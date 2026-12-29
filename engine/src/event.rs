use std::fmt;

/// What a field of an event can hold.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub enum Value {
    Num(f64),
    Str(String),
}

impl From<f64> for Value {
    fn from(number: f64) -> Self {
        Self::Num(number)
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Str(text.to_owned())
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Self::Str(text)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Num(number) => write!(f, "{number}"),
            Self::Str(text) => f.write_str(text),
        }
    }
}

/// Something that happened, at a time in milliseconds since 1970.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub time: i64,
    /// Sorted by name, and every name is there once.
    fields: Vec<(String, Value)>,
}

impl Event {
    /// If a name comes twice, the last one counts. Infinite numbers are kept as text, so that all
    /// numbers in the store can be compared and added up.
    pub fn new<N: Into<String>>(time: i64, fields: impl IntoIterator<Item = (N, Value)>) -> Self {
        let mut fields: Vec<(String, Value)> = fields
            .into_iter()
            .map(|(name, value)| {
                let value = match value {
                    Value::Num(number) if !number.is_finite() => Value::Str(number.to_string()),
                    // Turns -0 into 0.
                    Value::Num(number) => Value::Num(number + 0.0),
                    text => text,
                };
                (name.into(), value)
            })
            .collect();
        fields.reverse();
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        fields.dedup_by(|a, b| a.0 == b.0);
        Self { time, fields }
    }

    pub fn fields(&self) -> &[(String, Value)] {
        &self.fields
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        let at = self.fields.binary_search_by(|field| field.0.as_str().cmp(name)).ok()?;
        Some(&self.fields[at].1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_of_two_fields_with_one_name_counts() {
        let event = Event::new(0, [("b", 1.0.into()), ("a", "x".into()), ("b", 2.0.into())]);
        assert_eq!(event.fields().len(), 2);
        assert_eq!(event.get("b"), Some(&Value::Num(2.0)));
        assert_eq!(event.get("c"), None);
    }

    #[test]
    fn numbers_are_always_comparable() {
        let event = Event::new(0, [("a", f64::NAN.into()), ("b", (-0.0).into())]);
        assert_eq!(event.get("a"), Some(&"NaN".into()));
        assert!(matches!(event.get("b"), Some(Value::Num(zero)) if zero.is_sign_positive()));
    }
}
