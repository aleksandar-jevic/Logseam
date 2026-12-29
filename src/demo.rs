//! A made-up web shop that logs what it does, so that there is something to search for.
//!
//! Every three hours, someone releases a bad version of the payment service, and it takes them a while
//! to notice.

use logseam_engine::{Event, Value};

const SECOND: i64 = 1000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;

const CYCLE: i64 = 3 * HOUR;
/// From the bad release to the end of it.
const TROUBLE: i64 = 22 * MINUTE;

const REGIONS: [&str; 3] = ["eu-west", "us-east", "ap-south"];
const PRODUCTS: [&str; 8] = [
    "rope", "anchor", "lantern", "compass", "oilskin", "winch", "sextant", "fender",
];

/// Makes up events in order of time. The same seed always tells the same story.
pub struct Shop {
    random: Random,
    /// When a bad release happens. The others are whole cycles away.
    release: i64,
    now: i64,
    next_visit: i64,
    /// Later steps of visits that have begun already.
    to_come: Vec<Event>,
}

impl Shop {
    /// Starts at a time, with a release happening at another.
    pub fn new(seed: u64, start: i64, release: i64) -> Self {
        Self {
            random: Random(seed),
            release,
            now: start,
            next_visit: start,
            to_come: Vec::new(),
        }
    }

    /// Everything that happens until then, since the last call.
    pub fn until(&mut self, end: i64) -> Vec<Event> {
        let mut log = std::mem::take(&mut self.to_come);
        self.releases(end, &mut log);
        while self.next_visit < end {
            self.visit(self.next_visit, &mut log);
            // Busier at some hours than at others.
            let hour = self.next_visit as f64 / HOUR as f64;
            let pause = 130.0 + 45.0 * (hour * 1.3).sin();
            self.next_visit += self.random.around(pause) as i64 + 1;
        }
        self.now = end;
        log.sort_by_key(|event| event.time);
        self.to_come = log.split_off(log.partition_point(|event| event.time < end));
        log
    }

    fn releases(&self, end: i64, log: &mut Vec<Event>) {
        let mut say = |time: i64, message: &str, version: &str| {
            if self.now <= time && time < end {
                log.push(event(
                    time,
                    "info",
                    "deploy",
                    message,
                    [("version", version.into()), ("target", "payments".into())],
                ));
            }
        };
        let first = self.now - (self.now - self.release).rem_euclid(CYCLE);
        for release in (0..).map(|i| first + i * CYCLE).take_while(|release| *release < end) {
            say(release, "Released payments 4.12.0", "4.12.0");
            say(release + TROUBLE, "Rolled payments back to 4.11.3", "4.11.3");
        }
    }

    /// A customer opens a page, and several services have something to say about it.
    fn visit(&mut self, start: i64, log: &mut Vec<Event>) {
        // How bad things are, from 0 to 1.
        let since_release = (start - self.release).rem_euclid(CYCLE);
        let trouble = if since_release < TROUBLE {
            (since_release as f64 / (6 * MINUTE) as f64).min(1.0)
        } else {
            0.0
        };

        let random = &mut self.random;
        let region = REGIONS[random.weighted(&[5, 4, 2])];
        let trace = format!("{:016x}", random.next());
        let product = PRODUCTS[random.weighted(&[9, 7, 6, 5, 4, 3, 2, 1])];
        let id = random.below(4_000);
        let common = || vec![("trace", Value::from(trace.as_str())), ("region", region.into())];

        let (route, path) = match random.weighted(&[50, 25, 15, 10]) {
            0 => ("/products/{id}", format!("/products/{id}")),
            1 => ("/search", format!("/search?q={product}")),
            2 => ("/basket", "/basket".to_owned()),
            _ => ("/checkout", "/checkout".to_owned()),
        };
        let mut time = start;
        let mut status = 200;
        let mut push = |time, level, service, message: String, more: Vec<(&'static str, Value)>| {
            log.push(event(time, level, service, &message, common().into_iter().chain(more)));
        };

        match route {
            "/products/{id}" => {
                let is_cached = random.chance(0.8);
                let took = if is_cached {
                    random.around(1.5)
                } else {
                    random.around(24.0)
                };
                time += took as i64;
                let from = if is_cached { "cache" } else { "database" };
                push(
                    time,
                    "debug",
                    "catalog",
                    format!("Loaded product {id} from {from}"),
                    vec![("duration_ms", tenths(took)), ("source", from.into())],
                );
                if random.chance(0.02) {
                    status = 404;
                    push(
                        time,
                        "warn",
                        "catalog",
                        format!("Product {id} is not for sale any more"),
                        vec![],
                    );
                } else if took > 90.0 {
                    push(
                        time,
                        "warn",
                        "catalog",
                        format!("Slow query for product {id}"),
                        vec![("duration_ms", tenths(took)), ("table", "products".into())],
                    );
                }
            }
            "/search" => {
                let took = random.around(38.0);
                time += took as i64;
                let hits = random.below(120);
                push(
                    time,
                    "info",
                    "search",
                    format!("Found {hits} products for \"{product}\""),
                    vec![("duration_ms", tenths(took)), ("hits", (hits as f64).into())],
                );
            }
            "/basket" => {
                time += random.around(6.0) as i64;
                push(
                    time,
                    "debug",
                    "checkout",
                    format!("Basket now has {} items", 1 + random.below(6)),
                    vec![("product", product.into())],
                );
            }
            _ => {
                let order = 100_000 + random.below(900_000);
                let amount = (random.around(60.0) * 100.0).round() / 100.0 + 4.0;
                let more = || vec![("order", Value::from(format!("A-{order}"))), ("amount", amount.into())];
                push(time, "info", "checkout", format!("Order A-{order} placed"), more());

                // The new version breaks one region first, and the others a little.
                let share = if region == "eu-west" { 0.75 } else { 0.12 };
                let card = ["northcard", "payline"][random.weighted(&[3, 2])];
                if random.chance(trouble * share) {
                    for attempt in 1..=3 {
                        time += 3000 + random.below(40) as i64;
                        let mut fields = more();
                        fields.extend([
                            ("provider", card.into()),
                            ("attempt", f64::from(attempt).into()),
                            ("duration_ms", 3000.0.into()),
                            ("version", "4.12.0".into()),
                        ]);
                        push(
                            time,
                            "warn",
                            "payments",
                            format!("No answer from {card} after 3000 ms, attempt {attempt} of 3"),
                            fields,
                        );
                    }
                    let mut fields = more();
                    fields.extend([("provider", card.into()), ("version", "4.12.0".into())]);
                    push(
                        time,
                        "error",
                        "payments",
                        format!("Payment for order A-{order} timed out: connection pool exhausted"),
                        fields,
                    );
                    push(
                        time + 2,
                        "error",
                        "checkout",
                        format!("Order A-{order} failed: payment service unavailable"),
                        more(),
                    );
                    status = 502;
                } else {
                    let took = random.around(210.0 + 900.0 * trouble);
                    time += took as i64;
                    let is_declined = random.chance(0.04);
                    let mut fields = more();
                    fields.extend([("provider", card.into()), ("duration_ms", tenths(took))]);
                    if is_declined {
                        status = 402;
                        push(
                            time,
                            "warn",
                            "payments",
                            format!("Card declined for order A-{order}"),
                            fields,
                        );
                    } else {
                        push(
                            time,
                            "info",
                            "payments",
                            format!("Order A-{order} paid with {card}"),
                            fields,
                        );
                        push(
                            time + 40,
                            "info",
                            "mailer",
                            format!("Confirmation for order A-{order} sent"),
                            vec![("template", "order-paid".into())],
                        );
                    }
                }
            }
        }

        if random.chance(0.0006) {
            status = 500;
            push(
                time,
                "error",
                "gateway",
                "Worker stopped: index out of range in template \"footer\"".to_owned(),
                vec![],
            );
        }
        let method = if route == "/checkout" { "POST" } else { "GET" };
        let level = match status {
            500.. => "error",
            400.. => "warn",
            _ => "info",
        };
        let took = (time - start) as f64 + random.around(3.0);
        push(
            start + took as i64,
            level,
            "gateway",
            format!("{method} {path} {status}"),
            vec![
                ("method", method.into()),
                ("route", route.into()),
                ("status", f64::from(status).into()),
                ("duration_ms", tenths(took)),
            ],
        );
    }
}

fn event<'a>(
    time: i64,
    level: &str,
    service: &str,
    message: &str,
    more: impl IntoIterator<Item = (&'a str, Value)>,
) -> Event {
    let fixed = [
        ("level", level.into()),
        ("service", service.into()),
        ("message", message.into()),
    ];
    Event::new(time, fixed.into_iter().chain(more))
}

fn tenths(number: f64) -> Value {
    Value::Num((number * 10.0).round() / 10.0)
}

/// SplitMix64: a few lines, and good enough for a story.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    /// From 0 up to, but not including, 1.
    fn share(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    fn chance(&mut self, share: f64) -> bool {
        self.share() < share
    }

    fn weighted(&mut self, weights: &[u64]) -> usize {
        let mut left = self.below(weights.iter().sum());
        weights
            .iter()
            .position(|&weight| left.checked_sub(weight).map(|rest| left = rest).is_none())
            .unwrap_or(0)
    }

    /// Mostly near the usual, sometimes several times as much. Response times are like that.
    fn around(&mut self, usual: f64) -> f64 {
        let normal = (0..12).map(|_| self.share()).sum::<f64>() - 6.0;
        usual * (normal * 0.55).exp()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_same_story_in_one_go_and_in_pieces() {
        let whole = Shop::new(1, 0, MINUTE).until(10 * MINUTE);
        let mut shop = Shop::new(1, 0, MINUTE);
        let pieces: Vec<Event> = (1..=40).flat_map(|i| shop.until(i * 15 * SECOND)).collect();
        assert!(pieces.is_sorted_by_key(|event| event.time));
        assert_eq!(pieces.len(), whole.len());
        assert!(
            pieces
                .iter()
                .map(|event| event.time)
                .eq(whole.iter().map(|event| event.time))
        );
    }

    #[test]
    fn payments_fail_between_the_release_and_the_rollback() {
        let failures = |from, to| {
            let mut shop = Shop::new(1, from, 0);
            let events = shop.until(to);
            events
                .iter()
                .filter(|event| event.get("status") == Some(&502.0.into()))
                .count()
        };
        assert!(failures(5 * MINUTE, 20 * MINUTE) > 50);
        assert_eq!(failures(TROUBLE, 60 * MINUTE), 0);
    }
}
