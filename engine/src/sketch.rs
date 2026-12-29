use std::collections::BTreeMap;

/// Each step is 2% wider than the one before, so its middle is within 1% of everything in it.
const GROWTH: f64 = 1.02;

/// Numbers smaller than this count as zero.
const TINY: f64 = 1e-9;

/// Estimates percentiles without keeping the numbers, to within 1% of the exact answer.
///
/// It counts the numbers in steps that grow with their size (a DDSketch). Sketches of different
/// threads can be added up without losing any accuracy, which averages of percentiles can't.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sketch {
    /// Negative steps are for negative numbers, mirrored. Smallest number first.
    steps: BTreeMap<(i8, i32), u64>,
    count: u64,
}

impl Sketch {
    pub fn add(&mut self, number: f64) {
        let step = if number.abs() < TINY {
            (0, 0)
        } else {
            let size = (number.abs().ln() / GROWTH.ln()).ceil() as i32;
            if number > 0.0 { (1, size) } else { (-1, -size) }
        };
        *self.steps.entry(step).or_default() += 1;
        self.count += 1;
    }

    pub fn merge(&mut self, other: &Self) {
        for (&step, count) in &other.steps {
            *self.steps.entry(step).or_default() += count;
        }
        self.count += other.count;
    }

    /// The smallest number that at least this share of all numbers don't exceed.
    pub fn quantile(&self, share: f64) -> Option<f64> {
        let mut left = ((share * self.count as f64).ceil() as u64).max(1);
        for (&(sign, step), &count) in &self.steps {
            if left <= count {
                let middle = 2.0 * GROWTH.powi(step * i32::from(sign)) / (GROWTH + 1.0);
                return Some(middle * f64::from(sign));
            }
            left -= count;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn is_within_one_percent(
            mut numbers in prop::collection::vec(prop_oneof![-1e6..1e6, -1.0..1.0, Just(0.0)], 1..300),
            split in 0..300_usize,
            share in 0.0..=1.0_f64,
        ) {
            let (mut sketch, mut other) = (Sketch::default(), Sketch::default());
            for (i, &number) in numbers.iter().enumerate() {
                if i < split { sketch.add(number) } else { other.add(number) }
            }
            sketch.merge(&other);

            numbers.sort_by(f64::total_cmp);
            let rank = ((share * numbers.len() as f64).ceil() as usize).max(1);
            let exact: f64 = numbers[rank - 1];
            let estimate = sketch.quantile(share).unwrap();
            prop_assert!((estimate - exact).abs() <= exact.abs() * 0.01 + TINY, "{estimate} for {exact}");
        }
    }

    #[test]
    fn nothing_has_no_percentiles() {
        assert_eq!(Sketch::default().quantile(0.5), None);
    }
}
