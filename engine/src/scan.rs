//! Finds the rows of a block that a filter lets through.

use crate::bits::Bitmap;
use crate::block::Block;
use crate::query::{Filter, Literal, MESSAGE, Op};

/// Nothing means that no row can match, and that this was clear without unpacking any column: from
/// the smallest and largest number, the dictionary, or the Bloom filter.
pub fn select(filter: &Filter, block: &Block) -> Option<Bitmap> {
    match filter {
        Filter::All => Some(Bitmap::all(block.len)),
        Filter::Not(filter) => Some(select(filter, block).map_or_else(|| Bitmap::all(block.len), Bitmap::not)),
        Filter::And(filters) => {
            let mut result = Bitmap::all(block.len);
            // Looking for text is the most work, so it comes last and often isn't needed any more.
            let (slow, fast): (Vec<_>, Vec<_>) = filters.iter().partition(|filter| is_slow(filter));
            for filter in fast.into_iter().chain(slow) {
                result.and(&select(filter, block)?);
                if result.is_empty() {
                    break;
                }
            }
            Some(result)
        }
        Filter::Or(filters) => either(filters.iter().map(|filter| select(filter, block))),
        Filter::Has(name) => {
            let field = block.field(name)?;
            either([
                field.texts.as_ref().map(|texts| texts.present()),
                field.numbers.as_ref().map(|numbers| numbers.present.clone()),
            ])
        }
        Filter::Message(part) => block.field(MESSAGE)?.texts.as_ref()?.containing(part),
        Filter::Compare {
            field,
            op,
            value: Literal { text, number },
        } => {
            let field = block.field(field)?;
            either([
                field.texts.as_ref().and_then(|texts| match op {
                    Op::Eq => texts.equal_to(text),
                    Op::Contains => texts.containing(text),
                    Op::Lt | Op::Le | Op::Gt | Op::Ge => None,
                }),
                field
                    .numbers
                    .as_ref()
                    .zip(*number)
                    .and_then(|(numbers, than)| numbers.compare(*op, than)),
            ])
        }
    }
}

fn is_slow(filter: &Filter) -> bool {
    match filter {
        Filter::Not(filter) => is_slow(filter),
        Filter::And(filters) | Filter::Or(filters) => filters.iter().any(is_slow),
        Filter::Message(_) | Filter::Compare { op: Op::Contains, .. } => true,
        Filter::All | Filter::Has(_) | Filter::Compare { .. } => false,
    }
}

fn either(maps: impl IntoIterator<Item = Option<Bitmap>>) -> Option<Bitmap> {
    maps.into_iter().flatten().reduce(|mut all, map| {
        all.or(&map);
        all
    })
}
