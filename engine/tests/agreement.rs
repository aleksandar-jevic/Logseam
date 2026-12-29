//! The engine must find exactly what a plain loop over all events finds, for any events, any query,
//! and any way of cutting the events into blocks and files.

use std::collections::BTreeMap;

use logseam_engine::{
    Aggregate, Event, Filter, Function, Literal, Op, Options, Query, Request, Store, Table, Value, facets, search,
};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;

fn field() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["level", "service", "message", "ms", "code", "nowhere"]).prop_map(str::to_owned)
}

fn text() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "error",
            "warn",
            "INFO",
            "info",
            "timed out",
            "Timed",
            "500",
            "7",
            "",
            "é",
            "a\"b\\"
        ])
        .prop_map(str::to_owned),
        "[a-c ]{0,6}",
    ]
}

fn number() -> impl Strategy<Value = f64> {
    prop_oneof![
        (-3..10_i32).prop_map(f64::from),
        Just(500.0),
        Just(0.5),
        -1e300..1e300,
        Just(9e15),
        Just(-9e15)
    ]
}

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![text().prop_map(Value::Str), number().prop_map(Value::Num)]
}

fn event() -> impl Strategy<Value = Event> {
    let time = prop_oneof![20 => 0..2_000_i64, 1 => any::<i64>()];
    // Messages that mostly differ, so that they are stored the way real messages are.
    let message = option::weighted(0.8, prop_oneof![4 => "[a-c]{1,6} (timed out|Timed|7)?", 1 => text()]);
    (time, message, vec((field(), value()), 0..4)).prop_map(|(time, message, fields)| {
        let fields = fields.into_iter().filter(|(name, _)| name != "nowhere");
        Event::new(
            time,
            fields.chain(message.map(|message| ("message".to_owned(), message.into()))),
        )
    })
}

fn literal() -> impl Strategy<Value = Literal> {
    prop_oneof![
        text().prop_map(|text| Literal { text, number: None }),
        number().prop_map(|number| Literal {
            text: number.to_string(),
            number: Some(number)
        }),
    ]
}

fn filter() -> impl Strategy<Value = Filter> {
    let numeric = prop::sample::select(vec![Op::Eq, Op::Lt, Op::Le, Op::Gt, Op::Ge]);
    let leaf = prop_oneof![
        field().prop_map(Filter::Has),
        text().prop_map(Filter::Message),
        (field(), prop::sample::select(vec![Op::Eq, Op::Contains]), literal())
            .prop_map(|(field, op, value)| Filter::Compare { field, op, value }),
        (field(), numeric, number()).prop_map(|(field, op, number)| Filter::Compare {
            field,
            op,
            value: Literal {
                text: number.to_string(),
                number: Some(number)
            },
        }),
    ];
    leaf.prop_recursive(3, 12, 3, |inner| {
        prop_oneof![
            inner.clone().prop_map(|filter| Filter::Not(Box::new(filter))),
            vec(inner.clone(), 2..4).prop_map(Filter::And),
            vec(inner, 2..4).prop_map(Filter::Or),
        ]
    })
}

fn table() -> impl Strategy<Value = Table> {
    let function = prop_oneof![
        Just(Function::Sum),
        Just(Function::Avg),
        Just(Function::Min),
        Just(Function::Max),
        (1..=99_u8).prop_map(Function::Percentile),
    ];
    let aggregate = prop_oneof![
        Just(Aggregate::Count),
        (function, field()).prop_map(|(function, field)| Aggregate::Of(function, field))
    ];
    (vec(aggregate, 1..3), vec(field(), 0..3), 1..30_usize).prop_map(|(aggregates, by, limit)| Table {
        aggregates,
        by,
        limit,
    })
}

fn query() -> impl Strategy<Value = Query> {
    let filter = prop_oneof![1 => Just(Filter::All), 6 => filter()];
    (filter, option::of(table())).prop_map(|(filter, table)| Query { filter, table })
}

/// Works out an aggregate the simple way.
fn aggregate(aggregate: &Aggregate, events: &[&Event]) -> Option<f64> {
    let Aggregate::Of(function, field) = aggregate else {
        return Some(events.len() as f64);
    };
    let mut numbers: Vec<f64> = events
        .iter()
        .filter_map(|event| match event.get(field) {
            Some(Value::Num(number)) => Some(*number),
            _ => None,
        })
        .collect();
    numbers.sort_by(f64::total_cmp);
    let (first, last) = (*numbers.first()?, *numbers.last()?);
    Some(match function {
        Function::Sum => numbers.iter().sum(),
        Function::Avg => numbers.iter().sum::<f64>() / numbers.len() as f64,
        Function::Min => first,
        Function::Max => last,
        Function::Percentile(percent) => {
            let rank = (f64::from(*percent) / 100.0 * numbers.len() as f64).ceil() as usize;
            numbers[rank.max(1) - 1]
        }
    })
}

/// Percentiles are estimates, and sums depend a little on the order.
fn is_close(a: Option<f64>, b: Option<f64>, scale: f64) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= b.abs() * 0.0101 + scale * 1e-9 + 1e-9,
        _ => a == b,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn the_engine_agrees_with_a_plain_loop(
        batches in vec(vec(event(), 0..100), 0..4),
        query in query(),
        (from, to) in (option::of(0..2_000_i64), option::of(0..2_000_i64)),
        options in (1..120_usize, 1..4_usize).prop_map(|(block_events, segment_blocks)| Options { block_events, segment_blocks }),
        wanted in 0..20_usize,
        reopen: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path(), options).unwrap();
        for batch in &batches {
            store.append(batch.clone()).unwrap();
        }
        if reopen {
            drop(store);
            store = Store::open(dir.path(), options).unwrap();
        }
        let all: Vec<&Event> = batches.iter().flatten().collect();
        prop_assert_eq!(store.stats().events, all.len());

        let request = Request { from, to, events: wanted, ..Request::new(query.clone()) };
        let snapshot = store.snapshot();
        let answer = search(&snapshot, &request).unwrap();

        let (first, end) = (from.unwrap_or(i64::MIN), to.unwrap_or(i64::MAX));
        let mut expected: Vec<&Event> =
            all.into_iter().filter(|event| first <= event.time && event.time < end && query.filter.matches(event)).collect();
        // Newest first, and of two at the same time, the one that arrived last.
        expected.sort_by_key(|event| event.time);
        expected.reverse();

        prop_assert_eq!(answer.matched, expected.len());
        prop_assert_eq!(answer.events.iter().collect::<Vec<_>>(), expected.iter().take(wanted).copied().collect::<Vec<_>>());

        prop_assert!(answer.histogram.bars.len() <= request.bars);
        prop_assert_eq!(answer.histogram.bars.iter().flatten().sum::<usize>(), expected.len());

        if let (Some(table), Some(found)) = (&query.table, &answer.table) {
            let mut groups: BTreeMap<String, Vec<&Event>> = BTreeMap::new();
            for event in &expected {
                let key: Vec<Option<&Value>> = table.by.iter().map(|name| event.get(name)).collect();
                groups.entry(format!("{key:?}")).or_default().push(event);
            }
            prop_assert_eq!(found.total_groups, groups.len());
            prop_assert_eq!(found.groups.len(), groups.len().min(table.limit));
            for group in &found.groups {
                let key: Vec<Option<&Value>> = group.key.iter().map(Option::as_ref).collect();
                let events = &groups[&format!("{key:?}")];
                for (kind, value) in table.aggregates.iter().zip(&group.values) {
                    let scale = events.iter().flat_map(|event| event.fields()).fold(0.0, |scale, (_, value)| match value {
                        Value::Num(number) => number.abs().max(scale),
                        Value::Str(_) => scale,
                    });
                    prop_assert!(is_close(*value, aggregate(kind, events), scale), "{kind}: {value:?}");
                }
                if let (Aggregate::Count, Some(bars)) = (&table.aggregates[0], &group.over_time) {
                    prop_assert_eq!(bars.iter().flatten().sum::<f64>(), events.len() as f64);
                }
            }
        }

        for facet in facets(&snapshot, &request) {
            let having: Vec<&Value> = expected.iter().filter_map(|event| event.get(&facet.field)).collect();
            prop_assert_eq!(facet.events, having.len());
            for (value, count) in &facet.values {
                prop_assert_eq!(*count, having.iter().filter(|other| **other == value).count());
            }
        }
    }

    #[test]
    fn a_query_means_the_same_after_writing_it_down(query in query()) {
        prop_assert_eq!(query.to_string().parse(), Ok(query));
    }

    #[test]
    fn no_text_makes_the_parser_crash(text in "[a-z0-9 ()|,~=<>!\"\\\\é.-]{0,40}") {
        if let Err(problem) = text.parse::<Query>() {
            // The place it points at must be one that can be shown.
            prop_assert!(text.get(problem.span).is_some());
        }
    }
}
