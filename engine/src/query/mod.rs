//! The query language: a filter, and optionally a table made from what it lets through.
//!
//! ```text
//! level = error and not "timed out" | count, p95(duration_ms) by service | limit 10
//! ```

mod lexer;
mod parser;

use std::fmt;
use std::ops::Range;
use std::str::FromStr;

use crate::event::{Event, Value};

/// The field that a bare word is looked for in.
pub const MESSAGE: &str = "message";

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub filter: Filter,
    pub table: Option<Table>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// Lets everything through.
    All,
    Not(Box<Filter>),
    And(Vec<Filter>),
    Or(Vec<Filter>),
    /// The event has this field.
    Has(String),
    /// The message contains this.
    Message(String),
    Compare {
        field: String,
        op: Op,
        value: Literal,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
    /// The text contains the value, in upper or lower case.
    Contains,
}

/// A value in a query. Without quotes, `500` is equal to the number and to the text; `"500"` is equal
/// to the text only.
#[derive(Clone, Debug, PartialEq)]
pub struct Literal {
    pub text: String,
    pub number: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub aggregates: Vec<Aggregate>,
    pub by: Vec<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Aggregate {
    Count,
    Of(Function, String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Function {
    Sum,
    Avg,
    Min,
    Max,
    /// From 1 to 99.
    Percentile(u8),
}

/// What is wrong with a query, and where.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct QueryError {
    pub message: String,
    /// In bytes from the start of the query.
    pub span: Range<usize>,
}

impl FromStr for Query {
    type Err = QueryError;

    fn from_str(text: &str) -> Result<Self, QueryError> {
        parser::parse(text)
    }
}

impl Filter {
    /// Decides for a single event. This is what the words of the language mean: searching whole
    /// blocks must come to the same answers, and the tests hold it to that.
    pub fn matches(&self, event: &Event) -> bool {
        match self {
            Self::All => true,
            Self::Not(filter) => !filter.matches(event),
            Self::And(filters) => filters.iter().all(|filter| filter.matches(event)),
            Self::Or(filters) => filters.iter().any(|filter| filter.matches(event)),
            Self::Has(field) => event.get(field).is_some(),
            Self::Message(part) => event.get(MESSAGE).is_some_and(|value| contains(value, part)),
            Self::Compare {
                field,
                op,
                value: wanted,
            } => event.get(field).is_some_and(|value| wanted.compare(*op, value)),
        }
    }
}

impl Literal {
    fn compare(&self, op: Op, value: &Value) -> bool {
        match (op, value, self.number) {
            (Op::Contains, value, _) => contains(value, &self.text),
            (Op::Eq, Value::Str(text), _) => *text == self.text,
            (Op::Eq, Value::Num(number), Some(wanted)) => *number == wanted,
            (Op::Lt, Value::Num(number), Some(limit)) => *number < limit,
            (Op::Le, Value::Num(number), Some(limit)) => *number <= limit,
            (Op::Gt, Value::Num(number), Some(limit)) => *number > limit,
            (Op::Ge, Value::Num(number), Some(limit)) => *number >= limit,
            _ => false,
        }
    }
}

fn contains(value: &Value, part: &str) -> bool {
    matches!(value, Value::Str(text) if text.to_ascii_lowercase().contains(&part.to_ascii_lowercase()))
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.filter)?;
        if let Some(table) = &self.table {
            write!(f, "| {}", list(&table.aggregates))?;
            if !table.by.is_empty() {
                write!(f, " by {}", table.by.join(", "))?;
            }
            write!(f, " | limit {}", table.limit)?;
        }
        Ok(())
    }
}

impl fmt::Display for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let nested = |filter: &Self| match filter {
            Self::And(_) | Self::Or(_) => format!("({filter})"),
            _ => filter.to_string(),
        };
        match self {
            Self::All => Ok(()),
            Self::Not(filter) => write!(f, "not {}", nested(filter)),
            Self::And(filters) => f.write_str(&filters.iter().map(nested).collect::<Vec<_>>().join(" and ")),
            Self::Or(filters) => f.write_str(&filters.iter().map(nested).collect::<Vec<_>>().join(" or ")),
            Self::Has(field) => write!(f, "has {field}"),
            Self::Message(part) => write_quoted(f, part),
            Self::Compare { field, op, value } => {
                let op = match op {
                    Op::Eq => "=",
                    Op::Lt => "<",
                    Op::Le => "<=",
                    Op::Gt => ">",
                    Op::Ge => ">=",
                    Op::Contains => "~",
                };
                write!(f, "{field} {op} ")?;
                if value.number.is_some() {
                    f.write_str(&value.text)
                } else {
                    write_quoted(f, &value.text)
                }
            }
        }
    }
}

impl fmt::Display for Aggregate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (function, field) = match self {
            Self::Count => return f.write_str("count"),
            Self::Of(function, field) => (function, field),
        };
        match function {
            Function::Sum => write!(f, "sum({field})"),
            Function::Avg => write!(f, "avg({field})"),
            Function::Min => write!(f, "min({field})"),
            Function::Max => write!(f, "max({field})"),
            Function::Percentile(percent) => write!(f, "p{percent}({field})"),
        }
    }
}

fn list(items: &[impl fmt::Display]) -> String {
    items.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

fn write_quoted(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    write!(f, "\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}
