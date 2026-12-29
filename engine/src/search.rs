use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::bits::Bitmap;
use crate::block::{Block, Field};
use crate::column::Texts;
use crate::event::{Event, Value};
use crate::parallel;
use crate::query::{Aggregate, Function, Query, Table};
use crate::scan::select;
use crate::sketch::Sketch;
use crate::store::Snapshot;

/// The parts of a bar in the [`Histogram`].
pub const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "other"];

/// A table with more groups than this helps nobody and could take all memory.
const MAX_GROUPS: usize = 20_000;

/// So many groups are also followed over time.
const FOLLOWED: usize = 5;

/// A field with more different values than this is described and not listed.
const MAX_FACET_VALUES: usize = 200;
const SHOWN_FACET_VALUES: usize = 8;

/// Good widths for a bar, in milliseconds. After a day, it is doubled.
const STEPS: [i64; 20] = [
    1, 10, 100, 500, 1_000, 2_000, 5_000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000,
    1_800_000, 3_600_000, 10_800_000, 21_600_000, 86_400_000,
];

#[derive(Clone, Debug)]
pub struct Request {
    pub query: Query,
    /// The first time to look at.
    pub from: Option<i64>,
    /// The time to stop before.
    pub to: Option<i64>,
    /// The most bars that the histogram may have.
    pub bars: usize,
    /// How many of the matching events to return, newest first.
    pub events: usize,
}

impl Request {
    pub fn new(query: Query) -> Self {
        Self {
            query,
            from: None,
            to: None,
            bars: 80,
            events: 100,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// How many events the filter lets through.
    pub matched: usize,
    pub histogram: Histogram,
    /// The newest of them.
    pub events: Vec<Event>,
    pub table: Option<TableAnswer>,
    pub searched_events: usize,
    pub blocks: usize,
    /// Blocks that needed no unpacking to know that nothing in them matches.
    pub skipped_blocks: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Histogram {
    pub start: i64,
    /// The width of a bar in milliseconds.
    pub step: i64,
    /// For every bar, the events of each of the [`LEVELS`].
    pub bars: Vec<[usize; LEVELS.len()]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableAnswer {
    /// Largest first, by the first aggregate.
    pub groups: Vec<Group>,
    /// How many there are, including those over the limit.
    pub total_groups: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// A value for each field in `by`, or nothing for events without that field.
    pub key: Vec<Option<Value>>,
    /// A value for each aggregate, or nothing if there was no number to work with.
    pub values: Vec<Option<f64>>,
    /// The first aggregate for every bar of the histogram. Only the first few groups have this.
    pub over_time: Option<Vec<Option<f64>>>,
}

/// What a field holds in the matching events.
#[derive(Clone, Debug, PartialEq)]
pub struct Facet {
    pub field: String,
    /// How many events have it.
    pub events: usize,
    /// How many different values there are, if few enough to count.
    pub different: Option<usize>,
    /// The most frequent ones. Empty if there are too many different ones.
    pub values: Vec<(Value, usize)>,
    /// The smallest and largest number.
    pub range: Option<(f64, f64)>,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SearchError {
    #[error("This makes more than {MAX_GROUPS} groups. Narrow it down, or group by a field with fewer values")]
    TooManyGroups,
}

/// Which rows of each block match.
struct Matches<'a> {
    blocks: &'a [Arc<Block>],
    rows: Vec<Option<Bitmap>>,
}

impl<'a> Matches<'a> {
    fn find(snapshot: &'a Snapshot, request: &Request) -> Self {
        let blocks = &snapshot.blocks;
        let (from, to) = (request.from.unwrap_or(i64::MIN), request.to.unwrap_or(i64::MAX));
        let rows = parallel::map(blocks.len(), |i| {
            let mut rows = select(&request.query.filter, &blocks[i])?;
            rows.and(&blocks[i].between(from, to)?);
            Some(rows)
        });
        Self { blocks, rows }
    }

    /// Goes through the blocks with a match on all cores.
    fn fold<T: Send>(
        &self,
        start: impl Fn() -> T + Sync,
        step: impl Fn(&mut T, usize, &Block, &Bitmap) + Sync,
        merge: impl FnMut(&mut T, T),
    ) -> T {
        let with_matches: Vec<(usize, &Bitmap)> = (self.rows.iter().enumerate())
            .filter_map(|(i, rows)| rows.as_ref().filter(|rows| !rows.is_empty()).map(|rows| (i, rows)))
            .collect();
        parallel::fold(
            with_matches.len(),
            start,
            |result, at| {
                let (i, rows) = with_matches[at];
                step(result, i, &self.blocks[i], rows);
            },
            merge,
        )
    }
}

/// Answers a query.
pub fn search(snapshot: &Snapshot, request: &Request) -> Result<Answer, SearchError> {
    let matches = Matches::find(snapshot, request);
    let (histogram, newest) = overview(snapshot, request, &matches);
    let table = request
        .query
        .table
        .as_ref()
        .map(|table| fill(table, &matches, &histogram))
        .transpose()?;
    Ok(Answer {
        matched: matches.rows.iter().flatten().map(Bitmap::count).sum(),
        histogram,
        events: read(&matches, &newest),
        table,
        searched_events: snapshot.events(),
        blocks: snapshot.blocks.len(),
        skipped_blocks: matches.rows.iter().filter(|rows| rows.is_none()).count(),
    })
}

impl Histogram {
    fn new(snapshot: &Snapshot, request: &Request) -> Self {
        let (first, last) = snapshot.span().unwrap_or((0, 0));
        let from = request.from.unwrap_or(first);
        // The last moment that belongs to it.
        let last = request.to.map_or(last, |to| to.saturating_sub(1)).max(from);
        let bars_with = |step: i64| (i128::from(last.div_euclid(step)) - i128::from(from.div_euclid(step)) + 1) as u128;

        let most = request.bars.max(2) as u128;
        let step = STEPS
            .into_iter()
            .find(|&step| bars_with(step) <= most)
            .unwrap_or_else(|| {
                let mut step = STEPS[STEPS.len() - 1];
                while bars_with(step) > most {
                    step *= 2;
                }
                step
            });
        let bars = vec![[0; LEVELS.len()]; bars_with(step) as usize];
        Self {
            start: from.div_euclid(step).saturating_mul(step),
            step,
            bars,
        }
    }

    fn bar(&self, time: i64) -> usize {
        (time.div_euclid(self.step) - self.start.div_euclid(self.step)) as usize
    }
}

/// The time, block and row of an event.
type Place = (i64, usize, usize);

/// Memory that a thread uses again for every block. See [`Block::times`] for the reason.
#[derive(Default)]
struct Scratch {
    codes: Vec<u32>,
    groups: Vec<u32>,
    times: Vec<i64>,
}

fn overview(snapshot: &Snapshot, request: &Request, matches: &Matches) -> (Histogram, Vec<Place>) {
    let empty = Histogram::new(snapshot, request);
    let keep_newest = |newest: &mut Vec<Place>| {
        newest.sort_unstable_by(|a, b| b.cmp(a));
        newest.truncate(request.events);
    };
    let (histogram, newest, _) = matches.fold(
        || (empty.clone(), Vec::new(), Scratch::default()),
        |(histogram, newest, Scratch { codes, times, .. }), i, block, rows| {
            times.clear();
            times.extend(block.times());
            // What each code stands for. Zero stands for no level at all.
            let mut levels = vec![LEVELS.len() - 1];
            match block.field("level").and_then(|field| field.texts.as_ref()) {
                Some(texts) => levels.extend(texts.number(codes).iter().map(|value| level(value))),
                None => {
                    codes.clear();
                    codes.resize(block.len, 0);
                }
            }
            for row in rows.rows() {
                histogram.bars[empty.bar(times[row])][levels[codes[row] as usize]] += 1;
            }
            newest.extend(
                rows.rows_from_end()
                    .take(request.events)
                    .map(|row| (times[row], i, row)),
            );
            keep_newest(newest);
        },
        |(histogram, newest, _), (other, others, _)| {
            for (bar, other) in histogram.bars.iter_mut().zip(other.bars) {
                bar.iter_mut().zip(other).for_each(|(count, other)| *count += other);
            }
            newest.extend(others);
            keep_newest(newest);
        },
    );
    (histogram, newest)
}

fn level(text: &str) -> usize {
    match text.to_ascii_lowercase().as_str() {
        "error" | "err" | "fatal" | "critical" | "panic" => 0,
        "warn" | "warning" => 1,
        "info" | "notice" => 2,
        "debug" | "trace" => 3,
        _ => 4,
    }
}

/// Puts events back together, in the given order. Each block is unpacked once, whatever the order.
fn read(matches: &Matches, places: &[Place]) -> Vec<Event> {
    let mut by_block: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for (order, &(_, block, row)) in places.iter().enumerate() {
        by_block.entry(block).or_default().push((row, order));
    }
    let by_block: Vec<_> = by_block.into_iter().collect();
    let mut events: Vec<(usize, Event)> = parallel::map(by_block.len(), |i| {
        let (block, wanted) = &by_block[i];
        let mut wanted = wanted.clone();
        wanted.sort_unstable();
        let (rows, orders): (Vec<_>, Vec<_>) = wanted.into_iter().unzip();
        orders
            .into_iter()
            .zip(matches.blocks[*block].read(&rows))
            .collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect();
    events.sort_unstable_by_key(|(order, _)| *order);
    events.into_iter().map(|(_, event)| event).collect()
}

/// A value that can be looked up. Numbers are kept as bits, because floats have no hash.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    Num(u64),
    Str(String),
}

impl From<Key> for Value {
    fn from(key: Key) -> Self {
        match key {
            Key::Num(bits) => Self::Num(f64::from_bits(bits)),
            Key::Str(text) => Self::Str(text),
        }
    }
}

type GroupKey = Vec<Option<Key>>;

/// Numbers the different values of a field in a block. Row by row, zero means that there is none.
fn number_values(field: Option<&Field>, rows: &Bitmap, codes: &mut Vec<u32>) -> Vec<Key> {
    let mut keys: Vec<Key> = match field.and_then(|field| field.texts.as_ref()) {
        Some(texts) => texts.number(codes).into_iter().map(Key::Str).collect(),
        None => {
            codes.clear();
            codes.resize(rows.len(), 0);
            Vec::new()
        }
    };
    if let Some(numbers) = field.and_then(|field| field.numbers.as_ref()) {
        let mut known: HashMap<u64, u32> = HashMap::new();
        numbers.for_each(rows, |row, number| {
            let bits = number.to_bits();
            codes[row] = *known.entry(bits).or_insert_with(|| {
                keys.push(Key::Num(bits));
                keys.len() as u32
            });
        });
    }
    keys
}

/// Gives every matching row the number of its group within the block, and returns what the groups are.
fn number_groups(block: &Block, by: &[String], rows: &Bitmap, scratch: &mut Scratch) -> Vec<GroupKey> {
    let Scratch { codes, groups, .. } = scratch;
    groups.clear();
    groups.resize(block.len, 0);
    let mut keys: Vec<GroupKey> = vec![Vec::new()];
    for name in by {
        let values = number_values(block.field(name), rows, codes);
        // One slot for every pair of group and value is faster than hashing, if there are not too many.
        let width = values.len() + 1;
        let mut slots = if keys.len() * width <= block.len {
            vec![None; keys.len() * width]
        } else {
            Vec::new()
        };
        let mut known: HashMap<(u32, u32), Option<u32>> = HashMap::new();
        let mut longer = Vec::new();
        for row in rows.rows() {
            let (group, code) = (groups[row], codes[row]);
            let slot = match slots.get_mut(group as usize * width + code as usize) {
                Some(slot) => slot,
                None => known.entry((group, code)).or_insert(None),
            };
            groups[row] = *slot.get_or_insert_with(|| {
                let mut key = keys[group as usize].clone();
                key.push((code as usize).checked_sub(1).map(|at| values[at].clone()));
                longer.push(key);
                longer.len() as u32 - 1
            });
        }
        keys = longer;
    }
    keys
}

/// An aggregate that is being worked out. Two halves can be merged into a whole.
#[derive(Clone)]
enum Tally {
    Count(u64),
    Sum(f64, u64),
    Avg(f64, u64),
    Min(Option<f64>),
    Max(Option<f64>),
    Percentile(u8, Sketch),
}

impl Tally {
    fn new(aggregate: &Aggregate) -> Self {
        match aggregate {
            Aggregate::Count => Self::Count(0),
            Aggregate::Of(Function::Sum, _) => Self::Sum(0.0, 0),
            Aggregate::Of(Function::Avg, _) => Self::Avg(0.0, 0),
            Aggregate::Of(Function::Min, _) => Self::Min(None),
            Aggregate::Of(Function::Max, _) => Self::Max(None),
            Aggregate::Of(Function::Percentile(percent), _) => Self::Percentile(*percent, Sketch::default()),
        }
    }

    fn add(&mut self, number: f64) {
        match self {
            Self::Count(count) => *count += 1,
            Self::Sum(sum, count) | Self::Avg(sum, count) => {
                *sum += number;
                *count += 1;
            }
            Self::Min(min) => *min = Some(min.map_or(number, |min| min.min(number))),
            Self::Max(max) => *max = Some(max.map_or(number, |max| max.max(number))),
            Self::Percentile(_, sketch) => sketch.add(number),
        }
    }

    fn merge(&mut self, other: Self) {
        match (self, other) {
            (Self::Count(a), Self::Count(b)) => *a += b,
            (Self::Sum(sum, count), Self::Sum(other, more)) | (Self::Avg(sum, count), Self::Avg(other, more)) => {
                *sum += other;
                *count += more;
            }
            (Self::Min(a), Self::Min(b)) => *a = [*a, b].into_iter().flatten().reduce(f64::min),
            (Self::Max(a), Self::Max(b)) => *a = [*a, b].into_iter().flatten().reduce(f64::max),
            (Self::Percentile(_, a), Self::Percentile(_, b)) => a.merge(&b),
            _ => unreachable!("both halves are of the same aggregate"),
        }
    }

    fn result(&self) -> Option<f64> {
        match self {
            Self::Count(count) => Some(*count as f64),
            Self::Sum(sum, count) => (*count > 0).then_some(*sum),
            Self::Avg(sum, count) => (*count > 0).then(|| sum / *count as f64),
            Self::Min(number) | Self::Max(number) => *number,
            Self::Percentile(percent, sketch) => sketch.quantile(f64::from(*percent) / 100.0),
        }
    }
}

/// Calls back with every matching row that the aggregate counts, and with its number.
fn for_each_number(aggregate: &Aggregate, block: &Block, rows: &Bitmap, mut visit: impl FnMut(usize, f64)) {
    match aggregate {
        Aggregate::Count => rows.rows().for_each(|row| visit(row, 1.0)),
        Aggregate::Of(_, name) => {
            if let Some(numbers) = block.field(name).and_then(|field| field.numbers.as_ref()) {
                numbers.for_each(rows, visit);
            }
        }
    }
}

fn fill(table: &Table, matches: &Matches, histogram: &Histogram) -> Result<TableAnswer, SearchError> {
    let fresh: Vec<Tally> = table.aggregates.iter().map(Tally::new).collect();
    let combine = |groups: &mut HashMap<GroupKey, Vec<Tally>>, key: GroupKey, tallies: Vec<Tally>| {
        // Once there are too many, the result is thrown away, so there is no point in going on.
        if groups.len() > MAX_GROUPS {
            return;
        }
        match groups.get_mut(&key) {
            Some(known) => known
                .iter_mut()
                .zip(tallies)
                .for_each(|(tally, other)| tally.merge(other)),
            None => {
                groups.insert(key, tallies);
            }
        }
    };
    let (groups, _) = matches.fold(
        || (HashMap::new(), Scratch::default()),
        |(groups, scratch), _, block, rows| {
            let keys = number_groups(block, &table.by, rows, scratch);
            let mut tallies = vec![fresh.clone(); keys.len()];
            for (at, aggregate) in table.aggregates.iter().enumerate() {
                for_each_number(aggregate, block, rows, |row, number| {
                    tallies[scratch.groups[row] as usize][at].add(number)
                });
            }
            keys.into_iter()
                .zip(tallies)
                .for_each(|(key, tallies)| combine(groups, key, tallies));
        },
        |(groups, _), (others, _)| {
            others
                .into_iter()
                .for_each(|(key, tallies)| combine(groups, key, tallies))
        },
    );
    if groups.len() > MAX_GROUPS {
        return Err(SearchError::TooManyGroups);
    }

    let total_groups = groups.len();
    let mut groups: Vec<(GroupKey, Vec<Option<f64>>)> = groups
        .into_iter()
        .map(|(key, tallies)| (key, tallies.iter().map(Tally::result).collect()))
        .collect();
    groups.sort_unstable_by(|(key, a), (other_key, b)| {
        b[0].partial_cmp(&a[0])
            .expect("only finite numbers are stored")
            .then_with(|| key.cmp(other_key))
    });
    groups.truncate(table.limit);

    let followed: Vec<&GroupKey> = groups.iter().take(FOLLOWED).map(|(key, _)| key).collect();
    let mut over_time = follow(&followed, table, matches, histogram).into_iter();
    let groups = groups
        .into_iter()
        .map(|(key, values)| Group {
            key: key.into_iter().map(|part| part.map(Value::from)).collect(),
            values,
            over_time: over_time.next(),
        })
        .collect();
    Ok(TableAnswer { groups, total_groups })
}

/// Works out the first aggregate of a few groups for every bar of the histogram.
fn follow(followed: &[&GroupKey], table: &Table, matches: &Matches, histogram: &Histogram) -> Vec<Vec<Option<f64>>> {
    let aggregate = &table.aggregates[0];
    let fresh = vec![vec![Tally::new(aggregate); histogram.bars.len()]; followed.len()];
    let (tallies, _) = matches.fold(
        || (fresh.clone(), Scratch::default()),
        |(tallies, scratch), _, block, rows| {
            let keys = number_groups(block, &table.by, rows, scratch);
            let wanted: Vec<Option<usize>> = keys
                .iter()
                .map(|key| followed.iter().position(|followed| *followed == key))
                .collect();
            let Scratch { groups, times, .. } = scratch;
            times.clear();
            times.extend(block.times());
            for_each_number(aggregate, block, rows, |row, number| {
                if let Some(group) = wanted[groups[row] as usize] {
                    tallies[group][histogram.bar(times[row])].add(number);
                }
            });
        },
        |(all, _), (others, _)| {
            for (tally, other) in all.iter_mut().flatten().zip(others.into_iter().flatten()) {
                tally.merge(other);
            }
        },
    );
    tallies
        .iter()
        .map(|bars| bars.iter().map(Tally::result).collect())
        .collect()
}

/// Describes the fields of the matching events, most common first.
pub fn facets(snapshot: &Snapshot, request: &Request) -> Vec<Facet> {
    #[derive(Default)]
    struct Found {
        events: usize,
        counts: HashMap<Key, usize>,
        is_varied: bool,
        range: Option<(f64, f64)>,
    }
    impl Found {
        fn count(&mut self, key: Key, times: usize) {
            if !self.is_varied {
                *self.counts.entry(key).or_default() += times;
                self.is_varied = self.counts.len() > MAX_FACET_VALUES;
            }
        }

        fn widen(&mut self, range: (f64, f64)) {
            self.range = Some(
                self.range
                    .map_or(range, |(min, max)| (min.min(range.0), max.max(range.1))),
            );
        }
    }

    let matches = Matches::find(snapshot, request);
    let found = matches.fold(
        BTreeMap::<String, Found>::new,
        |all, _, block, matching| {
            for field in block.fields() {
                let mut found = Found::default();
                match &field.texts {
                    Some(Texts::Dictionary { values, codes }) => {
                        let codes: Vec<u64> = codes.iter().collect();
                        let mut counts = vec![0; values.len() + 1];
                        matching.rows().for_each(|row| counts[codes[row] as usize] += 1);
                        for (value, &count) in values.iter().zip(&counts[1..]).filter(|(_, count)| **count > 0) {
                            found.events += count;
                            found.count(Key::Str(value.clone()), count);
                        }
                    }
                    Some(texts @ Texts::Plain { .. }) => {
                        // Mostly different values: not worth unpacking just to find that out.
                        let mut rows = texts.present();
                        rows.and(matching);
                        found.events += rows.count();
                        found.is_varied = !rows.is_empty();
                    }
                    None => {}
                }
                if let Some(numbers) = &field.numbers {
                    numbers.for_each(matching, |_, number| {
                        found.events += 1;
                        found.count(Key::Num(number.to_bits()), 1);
                        found.widen((number, number));
                    });
                }
                if found.events > 0 {
                    merge(all, &field.name, found);
                }
            }
        },
        |all, others| others.into_iter().for_each(|(name, found)| merge(all, &name, found)),
    );

    fn merge(all: &mut BTreeMap<String, Found>, name: &str, other: Found) {
        let Some(found) = all.get_mut(name) else {
            all.insert(name.to_owned(), other);
            return;
        };
        found.events += other.events;
        found.is_varied |= other.is_varied;
        other
            .counts
            .into_iter()
            .for_each(|(key, times)| found.count(key, times));
        if let Some(range) = other.range {
            found.widen(range);
        }
    }

    let mut facets: Vec<Facet> = found
        .into_iter()
        .map(|(field, found)| {
            let mut counts: Vec<(Key, usize)> = if found.is_varied {
                Vec::new()
            } else {
                found.counts.into_iter().collect()
            };
            let different = (!found.is_varied).then_some(counts.len());
            counts.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            counts.truncate(SHOWN_FACET_VALUES);
            Facet {
                field,
                events: found.events,
                different,
                values: counts.into_iter().map(|(key, count)| (key.into(), count)).collect(),
                range: found.range,
            }
        })
        .collect();
    facets.sort_by_key(|facet| std::cmp::Reverse(facet.events));
    facets
}
