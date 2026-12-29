use std::ops::Range;

use super::lexer::{Token, tokens};
use super::{Aggregate, Filter, Function, Literal, Op, Query, QueryError, Table};

/// Queries come from outside, and every level of brackets takes some of the stack.
const MAX_DEPTH: usize = 50;

const MAX_LIMIT: usize = 1000;
const DEFAULT_LIMIT: usize = 20;

const FUNCTIONS: [&str; 10] = ["count", "sum", "avg", "min", "max", "p50", "p90", "p95", "p99", "limit"];

type Result<T> = std::result::Result<T, QueryError>;

pub fn parse(text: &str) -> Result<Query> {
    let mut parser = Parser {
        tokens: tokens(text)?,
        at: 0,
        depth: 0,
        end: text.len(),
    };
    let filter = match parser.peek() {
        None | Some(Token::Pipe) => Filter::All,
        _ => parser.any()?,
    };
    let table = if parser.take(&Token::Pipe) {
        Some(parser.table()?)
    } else {
        None
    };
    match parser.peek() {
        None => Ok(Query { filter, table }),
        Some(Token::Close) => Err(parser.error("There is no opening bracket for this one")),
        Some(_) => Err(parser.error("This doesn't belong here")),
    }
}

struct Parser {
    tokens: Vec<(Token, Range<usize>)>,
    at: usize,
    depth: usize,
    end: usize,
}

impl Parser {
    /// Conditions joined by `or`.
    fn any(&mut self) -> Result<Filter> {
        let mut filters = vec![self.every()?];
        while self.keyword("or") {
            filters.push(self.every()?);
        }
        Ok(if filters.len() == 1 {
            filters.remove(0)
        } else {
            Filter::Or(filters)
        })
    }

    /// Conditions joined by `and`, or just written next to each other.
    fn every(&mut self) -> Result<Filter> {
        let mut filters = vec![self.condition()?];
        loop {
            if !self.keyword("and") {
                match self.peek() {
                    None | Some(Token::Close | Token::Pipe) => break,
                    Some(Token::Word(word)) if word.eq_ignore_ascii_case("or") => break,
                    Some(_) => {}
                }
            }
            filters.push(self.condition()?);
        }
        Ok(if filters.len() == 1 {
            filters.remove(0)
        } else {
            Filter::And(filters)
        })
    }

    fn condition(&mut self) -> Result<Filter> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error("This is nested too deeply"));
        }
        let filter = self.condition_inside();
        self.depth -= 1;
        filter
    }

    fn condition_inside(&mut self) -> Result<Filter> {
        if self.keyword("not") {
            return Ok(Filter::Not(Box::new(self.condition()?)));
        }
        if self.take(&Token::Open) {
            let filter = self.any()?;
            return if self.take(&Token::Close) {
                Ok(filter)
            } else {
                Err(self.error("A closing bracket is missing here"))
            };
        }
        let first = self.peek().cloned();
        let word = match first {
            Some(Token::Quoted(text)) => {
                self.at += 1;
                if matches!(self.peek(), Some(Token::Op(_) | Token::NotEqual)) {
                    self.at -= 1;
                    return Err(self.error("Write the name of a field without quotes"));
                }
                return Ok(Filter::Message(text));
            }
            Some(Token::Word(word)) if !is_keyword(&word) => word,
            _ => return Err(self.error("A condition is missing here, such as level = error")),
        };
        self.at += 1;

        let (op, is_negated) = match self.peek() {
            Some(Token::Op(op)) => (*op, false),
            Some(Token::NotEqual) => (Op::Eq, true),
            Some(Token::Word(field)) if word.eq_ignore_ascii_case("has") && !is_keyword(field) => {
                let field = field.clone();
                self.at += 1;
                return Ok(Filter::Has(field));
            }
            _ => return Ok(Filter::Message(word)),
        };
        self.at += 1;
        let value = self.literal(op)?;
        let compare = Filter::Compare { field: word, op, value };
        Ok(if is_negated {
            Filter::Not(Box::new(compare))
        } else {
            compare
        })
    }

    fn literal(&mut self, op: Op) -> Result<Literal> {
        let literal = match self.peek() {
            Some(Token::Quoted(text)) => Literal {
                text: text.clone(),
                number: None,
            },
            Some(Token::Word(word)) => Literal {
                text: word.clone(),
                number: number(word),
            },
            _ => return Err(self.error("A value is missing here")),
        };
        if matches!(op, Op::Lt | Op::Le | Op::Gt | Op::Ge) && literal.number.is_none() {
            return Err(self.error("Only numbers can be larger or smaller"));
        }
        self.at += 1;
        Ok(literal)
    }

    fn table(&mut self) -> Result<Table> {
        let mut aggregates = vec![self.aggregate()?];
        while self.take(&Token::Comma) {
            aggregates.push(self.aggregate()?);
        }
        let mut by = Vec::new();
        if self.keyword("by") {
            by.push(self.name("The name of a field is missing here")?);
            while self.take(&Token::Comma) {
                by.push(self.name("The name of a field is missing here")?);
            }
        }
        let mut limit = DEFAULT_LIMIT;
        if self.take(&Token::Pipe) {
            if !self.keyword("limit") {
                return Err(self.error("Only limit can follow here, such as | limit 10"));
            }
            limit = match self.peek() {
                Some(Token::Word(word)) => word.parse().ok().filter(|limit| (1..=MAX_LIMIT).contains(limit)),
                _ => None,
            }
            .ok_or_else(|| self.error(&format!("A whole number from 1 to {MAX_LIMIT} belongs here")))?;
            self.at += 1;
        }
        Ok(Table { aggregates, by, limit })
    }

    fn aggregate(&mut self) -> Result<Aggregate> {
        const MISSING: &str = "Say what to work out, such as count or p95(duration_ms)";
        let start = self.at;
        let name = self.name(MISSING)?.to_ascii_lowercase();
        if name == "count" {
            if self.take(&Token::Open) && !self.take(&Token::Close) {
                return Err(self.error("count takes no field: it counts events"));
            }
            return Ok(Aggregate::Count);
        }
        let function = match name.as_str() {
            "sum" => Function::Sum,
            "avg" => Function::Avg,
            "min" => Function::Min,
            "max" => Function::Max,
            _ => match name.strip_prefix('p').and_then(|percent| percent.parse().ok()) {
                Some(percent @ 1..=99) => Function::Percentile(percent),
                _ => {
                    self.at = start;
                    return Err(self.error(&unknown(&name)));
                }
            },
        };
        if !self.take(&Token::Open) {
            return Err(self.error(&format!("{name} needs a field, such as {name}(duration_ms)")));
        }
        let field = self.name("The name of a field is missing here")?;
        if !self.take(&Token::Close) {
            return Err(self.error("A closing bracket is missing here"));
        }
        Ok(Aggregate::Of(function, field))
    }

    fn name(&mut self, otherwise: &str) -> Result<String> {
        match self.peek() {
            Some(Token::Word(word)) if !is_keyword(word) => {
                let word = word.clone();
                self.at += 1;
                Ok(word)
            }
            _ => Err(self.error(otherwise)),
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at).map(|(token, _)| token)
    }

    fn take(&mut self, wanted: &Token) -> bool {
        let is_next = self.peek() == Some(wanted);
        self.at += usize::from(is_next);
        is_next
    }

    fn keyword(&mut self, wanted: &str) -> bool {
        let is_next = matches!(self.peek(), Some(Token::Word(word)) if word.eq_ignore_ascii_case(wanted));
        self.at += usize::from(is_next);
        is_next
    }

    /// Points at the next token, or at the end if there is none.
    fn error(&self, message: &str) -> QueryError {
        let span = self
            .tokens
            .get(self.at)
            .map_or(self.end..self.end, |(_, span)| span.clone());
        QueryError {
            message: message.to_owned(),
            span,
        }
    }
}

fn is_keyword(word: &str) -> bool {
    ["and", "or", "not", "by"]
        .iter()
        .any(|keyword| word.eq_ignore_ascii_case(keyword))
}

/// Rust also reads `inf` and `nan` as numbers. Here they are words.
fn number(word: &str) -> Option<f64> {
    let starts_like_one = word
        .trim_start_matches(['-', '+', '.'])
        .starts_with(|first: char| first.is_ascii_digit());
    word.parse()
        .ok()
        .filter(|number: &f64| starts_like_one && number.is_finite())
}

fn unknown(name: &str) -> String {
    let closest = FUNCTIONS
        .iter()
        .map(|function| (distance(name, function), function))
        .min();
    match closest {
        Some((0, _)) => "There is nothing to limit yet. Start with count, for example".into(),
        Some((1..=2, function)) => format!("There is no {name}. Did you mean {function}?"),
        _ => format!("There is no {name}. There are count, sum, avg, min, max, and p1 to p99"),
    }
}

/// How many letters have to be added, removed or changed to turn one word into the other.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, from) in a.chars().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, to) in b.iter().enumerate() {
            let changed = diagonal + usize::from(from != *to);
            diagonal = row[j + 1];
            row[j + 1] = changed.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare(field: &str, op: Op, text: &str) -> Filter {
        Filter::Compare {
            field: field.into(),
            op,
            value: Literal {
                text: text.into(),
                number: number(text),
            },
        }
    }

    /// Fails with the message, and with the part of the query that it points at.
    fn problem(text: &str) -> (String, &str) {
        let error = parse(text).unwrap_err();
        (error.message, &text[error.span])
    }

    #[test]
    fn and_binds_tighter_than_or() {
        let query = parse("level = error or level=warn and duration_ms >= 500").unwrap();
        assert_eq!(
            query.filter,
            Filter::Or(vec![
                compare("level", Op::Eq, "error"),
                Filter::And(vec![
                    compare("level", Op::Eq, "warn"),
                    compare("duration_ms", Op::Ge, "500")
                ]),
            ])
        );
    }

    #[test]
    fn words_next_to_each_other_all_have_to_match() {
        let query = parse("timed \"not found\" service != mailer NOT has trace").unwrap();
        assert_eq!(
            query.filter,
            Filter::And(vec![
                Filter::Message("timed".into()),
                Filter::Message("not found".into()),
                Filter::Not(Box::new(compare("service", Op::Eq, "mailer"))),
                Filter::Not(Box::new(Filter::Has("trace".into()))),
            ])
        );
    }

    #[test]
    fn a_table_can_follow() {
        let query = parse("| count, P95(duration_ms) by service, status | limit 5").unwrap();
        assert_eq!(query.filter, Filter::All);
        assert_eq!(
            query.table,
            Some(Table {
                aggregates: vec![
                    Aggregate::Count,
                    Aggregate::Of(Function::Percentile(95), "duration_ms".into())
                ],
                by: vec!["service".into(), "status".into()],
                limit: 5,
            })
        );
    }

    #[test]
    fn mistakes_are_pointed_at() {
        assert_eq!(problem("level = "), ("A value is missing here".into(), ""));
        assert_eq!(
            problem("ms > fast"),
            ("Only numbers can be larger or smaller".into(), "fast")
        );
        assert_eq!(problem("a = \"b"), ("This quote is never closed".into(), "\"b"));
        assert_eq!(problem("(a or b"), ("A closing bracket is missing here".into(), ""));
        assert_eq!(
            problem("a) b"),
            ("There is no opening bracket for this one".into(), ")")
        );
        assert_eq!(
            problem("| cuont by service"),
            ("There is no cuont. Did you mean count?".into(), "cuont")
        );
        assert_eq!(
            problem("| avg"),
            ("avg needs a field, such as avg(duration_ms)".into(), "")
        );
        assert_eq!(
            problem("| count | limit 0"),
            ("A whole number from 1 to 1000 belongs here".into(), "0")
        );
        assert_eq!(problem("größe = ü and !x").1, "!");
    }

    #[test]
    fn endless_nesting_is_refused() {
        assert_eq!(problem(&"(".repeat(100_000)).0, "This is nested too deeply");
        assert_eq!(problem(&"not ".repeat(100_000)).0, "This is nested too deeply");
    }
}
