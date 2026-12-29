use std::ops::Range;

use super::{Op, QueryError};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    /// Anything without spaces and special characters: names, numbers, and words to look for.
    Word(String),
    Quoted(String),
    Op(Op),
    NotEqual,
    Open,
    Close,
    Comma,
    Pipe,
}

pub fn tokens(text: &str) -> Result<Vec<(Token, Range<usize>)>, QueryError> {
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, first)) = chars.next() {
        if first.is_whitespace() {
            continue;
        }
        let mut then = |wanted| chars.next_if(|(_, next)| *next == wanted).is_some();
        let token = match first {
            '(' => Token::Open,
            ')' => Token::Close,
            ',' => Token::Comma,
            '|' => Token::Pipe,
            '~' => Token::Op(Op::Contains),
            '=' => {
                // Many people write two out of habit.
                then('=');
                Token::Op(Op::Eq)
            }
            '<' => Token::Op(if then('=') { Op::Le } else { Op::Lt }),
            '>' => Token::Op(if then('=') { Op::Ge } else { Op::Gt }),
            '!' if then('=') => Token::NotEqual,
            '!' => {
                return Err(QueryError {
                    message: "Use != for \"not equal\", or not in front of a condition".into(),
                    span: start..start + 1,
                });
            }
            '"' => {
                let mut content = String::new();
                loop {
                    match chars.next() {
                        Some((_, '"')) => break,
                        Some((_, '\\')) => content.extend(chars.next().map(|(_, escaped)| escaped)),
                        Some((_, other)) => content.push(other),
                        None => {
                            return Err(QueryError {
                                message: "This quote is never closed".into(),
                                span: start..text.len(),
                            });
                        }
                    }
                }
                Token::Quoted(content)
            }
            _ => {
                let mut word = String::from(first);
                while let Some((_, next)) =
                    chars.next_if(|(_, next)| !next.is_whitespace() && !"()|,~=<>!\"".contains(*next))
                {
                    word.push(next);
                }
                Token::Word(word)
            }
        };
        let end = chars.peek().map_or(text.len(), |(at, _)| *at);
        tokens.push((token, start..end));
    }
    Ok(tokens)
}
