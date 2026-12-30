//! Statistics answerer, ported from upstream's 'searx/answerers/statistics.py'.
//!
//! Upstream reads the numbers with Babel ('babel.numbers.parse_decimal') and
//! formats the answer with Babel, too.  This port parses with Rust's
//! 'str::parse' (a comma is accepted as the decimal separator) and formats the
//! numbers itself, so grouping separators of a locale ("1.000,5") are not
//! understood - a documented simplification.

use super::{AnswerContext, Answerer};

/// The keywords of the answerer (upstream 'kw2func').
pub const KEYWORDS: &[&str] = &["mean", "median", "mode", "stddev", "sum"];

/// Function names that are accepted in addition to the keywords.
const ALIASES: &[(&str, &str)] = &[("average", "mean"), ("avg", "mean"), ("std", "stddev")];

/// The statistics answerer.
pub struct Statistics;

impl Answerer for Statistics {
    fn id(&self) -> &'static str {
        "statistics"
    }
    fn name(&self) -> &'static str {
        "Statistics functions"
    }
    fn description(&self) -> &'static str {
        "Compute mean/median/mode/stddev/sum of the arguments"
    }
    fn keywords(&self) -> &'static [&'static str] {
        KEYWORDS
    }
    fn answer(&self, query: &str, context: &AnswerContext) -> Vec<String> {
        let Some((function, numbers)) = parse_query(query) else {
            return Vec::new();
        };
        let result = evaluate(&function, &numbers).filter(|value| value.is_finite());
        let Some(result) = result else {
            return Vec::new();
        };
        vec![format_answer(&context.locale, &function, &numbers, result)]
    }
}

/// Resolve a function name (case insensitive, aliases included).
fn resolve_function(name: &str) -> Option<&'static str> {
    let lowered = name.to_lowercase();
    if let Some(known) = KEYWORDS.iter().find(|keyword| **keyword == lowered) {
        return Some(known);
    }
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == lowered)
        .map(|(_, target)| *target)
}

/// Parse "<function> <number>..." into the function and its arguments.
pub fn parse_query(query: &str) -> Option<(String, Vec<f64>)> {
    let parts: Vec<&str> = query.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let function = resolve_function(parts[0])?;
    let mut numbers = Vec::with_capacity(parts.len() - 1);
    for part in &parts[1..] {
        numbers.push(parse_number(part)?);
    }
    Some((function.to_string(), numbers))
}

/// Parse one number; a comma is accepted as the decimal separator.
pub fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim();
    text.parse::<f64>()
        .or_else(|_| text.replace(',', ".").parse::<f64>())
        .ok()
        .filter(|value| value.is_finite())
}

/// Evaluate one of the statistics functions.
pub fn evaluate(function: &str, numbers: &[f64]) -> Option<f64> {
    match function {
        "mean" => mean(numbers),
        "median" => median(numbers),
        "mode" => mode(numbers),
        "stddev" => stddev(numbers),
        "sum" => sum(numbers),
        _ => None,
    }
}

/// Exact integer arithmetic for the statistics below.
///
/// Every finite `f64` is an integer multiple of 2^-1074, so a sum of them
/// is an exact integer at that scale. Keeping that integer whole — instead
/// of rounding tiers or partials to one `f64` each — means a small residual
/// survives cancellation between large terms of either sign, wherever the
/// terms sit: `[2e154, -1e154, -1e154, 5.0]` sums to exactly 5, and the
/// mean of `[f64::MAX; 3]` is exactly `f64::MAX`. The only rounding is the
/// final conversion to `f64`, which is correctly rounded (nearest, ties to
/// even, subnormals included).
#[derive(Clone, Default)]
struct BigUint {
    /// Little-endian limbs, no trailing zero limbs.
    limbs: Vec<u64>,
}

impl BigUint {
    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn bit_len(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(top) => (self.limbs.len() - 1) * 64 + (64 - top.leading_zeros() as usize),
        }
    }

    fn compare(&self, other: &Self) -> std::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for index in (0..self.limbs.len()).rev() {
            if self.limbs[index] != other.limbs[index] {
                return self.limbs[index].cmp(&other.limbs[index]);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn add_assign(&mut self, other: &Self) {
        if self.limbs.len() < other.limbs.len() {
            self.limbs.resize(other.limbs.len(), 0);
        }
        let mut carry = 0u128;
        for (index, limb) in self.limbs.iter_mut().enumerate() {
            let addend = other.limbs.get(index).copied().unwrap_or(0) as u128;
            let total = *limb as u128 + addend + carry;
            *limb = total as u64;
            carry = total >> 64;
        }
        if carry != 0 {
            self.limbs.push(carry as u64);
        }
    }

    /// Subtract `other`, which must not be larger than `self`.
    fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0u128;
        for (index, limb) in self.limbs.iter_mut().enumerate() {
            let subtrahend = other.limbs.get(index).copied().unwrap_or(0) as u128 + borrow;
            let value = *limb as u128;
            if value >= subtrahend {
                *limb = (value - subtrahend) as u64;
                borrow = 0;
            } else {
                *limb = ((1u128 << 64) + value - subtrahend) as u64;
                borrow = 1;
            }
        }
        debug_assert_eq!(borrow, 0);
        self.trim();
    }

    /// Add `value << shift`.
    fn add_shifted(&mut self, value: u128, shift: usize) {
        if value == 0 {
            return;
        }
        for (chunk_index, chunk) in [value as u64, (value >> 64) as u64].into_iter().enumerate() {
            if chunk == 0 {
                continue;
            }
            let mut position = shift / 64 + chunk_index;
            let mut carry = (chunk as u128) << (shift % 64);
            while carry != 0 {
                if position >= self.limbs.len() {
                    self.limbs.resize(position + 1, 0);
                }
                let total = self.limbs[position] as u128 + (carry as u64) as u128;
                self.limbs[position] = total as u64;
                carry = (carry >> 64) + (total >> 64);
                position += 1;
            }
        }
    }

    fn mul_small(&mut self, factor: u64) {
        let mut carry = 0u128;
        for limb in &mut self.limbs {
            let total = *limb as u128 * factor as u128 + carry;
            *limb = total as u64;
            carry = total >> 64;
        }
        while carry != 0 {
            self.limbs.push(carry as u64);
            carry >>= 64;
        }
    }

    fn square(&self) -> Self {
        let mut result = BigUint {
            limbs: vec![0; self.limbs.len() * 2],
        };
        for (i, left) in self.limbs.iter().enumerate() {
            let mut carry = 0u128;
            for (j, right) in self.limbs.iter().enumerate() {
                let index = i + j;
                let total = result.limbs[index] as u128 + *left as u128 * *right as u128 + carry;
                result.limbs[index] = total as u64;
                carry = total >> 64;
            }
            let mut index = i + self.limbs.len();
            while carry != 0 {
                let total = result.limbs[index] as u128 + carry;
                result.limbs[index] = total as u64;
                carry = total >> 64;
                index += 1;
            }
        }
        result.trim();
        result
    }

    fn shl(&self, bits: usize) -> Self {
        if self.is_zero() {
            return BigUint::default();
        }
        let limb_shift = bits / 64;
        let bit_shift = bits % 64;
        let mut limbs = vec![0u64; self.limbs.len() + limb_shift + 1];
        for (index, limb) in self.limbs.iter().enumerate() {
            let shifted = (*limb as u128) << bit_shift;
            limbs[index + limb_shift] |= shifted as u64;
            limbs[index + limb_shift + 1] |= (shifted >> 64) as u64;
        }
        let mut result = BigUint { limbs };
        result.trim();
        result
    }

    /// Shift right, reporting whether any dropped bit was set.
    fn shr(&self, bits: usize) -> (Self, bool) {
        let limb_shift = bits / 64;
        let bit_shift = bits % 64;
        let mut sticky = self.limbs.iter().take(limb_shift).any(|limb| *limb != 0);
        if bit_shift != 0 {
            if let Some(limb) = self.limbs.get(limb_shift) {
                sticky |= limb & ((1u64 << bit_shift) - 1) != 0;
            }
        }
        let mut limbs = Vec::new();
        for index in limb_shift..self.limbs.len() {
            let low = self.limbs[index] >> bit_shift;
            let high = if bit_shift == 0 {
                0
            } else {
                self.limbs.get(index + 1).copied().unwrap_or(0) << (64 - bit_shift)
            };
            limbs.push(low | high);
        }
        let mut result = BigUint { limbs };
        result.trim();
        (result, sticky)
    }

    fn div_small(&self, divisor: u64) -> (Self, u64) {
        let mut limbs = vec![0u64; self.limbs.len()];
        let mut remainder = 0u128;
        for index in (0..self.limbs.len()).rev() {
            let current = (remainder << 64) | self.limbs[index] as u128;
            limbs[index] = (current / divisor as u128) as u64;
            remainder = current % divisor as u128;
        }
        let mut quotient = BigUint { limbs };
        quotient.trim();
        (quotient, remainder as u64)
    }

    /// The integer square root, rounded down.
    fn isqrt(&self) -> Self {
        if self.is_zero() {
            return BigUint::default();
        }
        let mut root = BigUint::default();
        let mut remainder = self.clone();
        let mut bit = BigUint::default();
        bit.add_shifted(1, (self.bit_len() - 1) & !1);
        while !bit.is_zero() {
            let mut trial = root.clone();
            trial.add_assign(&bit);
            if remainder.compare(&trial) != std::cmp::Ordering::Less {
                remainder.sub_assign(&trial);
                root = root.shr(1).0;
                root.add_assign(&bit);
            } else {
                root = root.shr(1).0;
            }
            bit = bit.shr(2).0;
        }
        root
    }

    /// The correctly rounded value of `self / divisor * 2^exponent`, as a
    /// magnitude; the caller applies any sign.
    fn to_f64(&self, divisor: u64, exponent: i32) -> f64 {
        if self.is_zero() || divisor == 0 {
            return 0.0;
        }
        // Scale so the quotient carries about 61 bits, then round once.
        let divisor_bits = 64 - divisor.leading_zeros() as i32;
        let shift = 61 - self.bit_len() as i32 + divisor_bits;
        let (scaled, dropped) = if shift >= 0 {
            (self.shl(shift as usize), false)
        } else {
            self.shr((-shift) as usize)
        };
        let (quotient, remainder) = scaled.div_small(divisor);
        let quotient = quotient.limbs.first().copied().unwrap_or(0) as u128
            | (quotient.limbs.get(1).copied().unwrap_or(0) as u128) << 64;
        debug_assert!(quotient < (1u128 << 62));
        let sticky = dropped || remainder != 0;
        // The true value is (quotient + f) * 2^scale_exp with 0 <= f < 1,
        // and f > 0 exactly when sticky is set.
        let scale_exp = exponent - shift;
        let quotient_bits = 128 - quotient.leading_zeros() as i32;
        let unbiased = quotient_bits - 1 + scale_exp;
        if unbiased > 1023 {
            return f64::INFINITY;
        }
        let bits = if unbiased >= -1022 {
            let drop = (quotient_bits - 53) as u32;
            let mut significand = round_shift(quotient, drop, sticky);
            let mut unbiased = unbiased;
            if significand >> 53 != 0 {
                significand >>= 1;
                unbiased += 1;
                if unbiased > 1023 {
                    return f64::INFINITY;
                }
            }
            ((unbiased + 1023) as u64) << 52 | (significand as u64 & ((1u64 << 52) - 1))
        } else {
            // Subnormal: the significand counts units of 2^-1074.
            let drop = -(scale_exp + 1074);
            if drop >= 63 {
                return 0.0;
            }
            debug_assert!(drop > 0);
            round_shift(quotient, drop as u32, sticky) as u64
        };
        f64::from_bits(bits)
    }
}

/// Round `value >> drop` to nearest, ties to even. `sticky` says a further
/// fraction below the dropped bits is present.
fn round_shift(value: u128, drop: u32, sticky: bool) -> u128 {
    if drop == 0 {
        return value;
    }
    let kept = value >> drop;
    let dropped = value & ((1u128 << drop) - 1);
    let half = 1u128 << (drop - 1);
    if dropped > half || (dropped == half && (sticky || kept % 2 == 1)) {
        kept + 1
    } else {
        kept
    }
}

/// Split a finite value into sign, mantissa and shift, so the value is
/// `mantissa << shift` units of 2^-1074.
fn decompose(value: f64) -> (bool, u64, usize) {
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as usize;
    let fraction = bits & ((1u64 << 52) - 1);
    if exponent == 0 {
        (value.is_sign_negative(), fraction, 0)
    } else {
        (
            value.is_sign_negative(),
            fraction | (1u64 << 52),
            exponent - 1,
        )
    }
}

/// An exact signed sum, in units of 2^-1074.
#[derive(Default)]
struct ExactSum {
    negative: bool,
    magnitude: BigUint,
    seen_nonzero: bool,
    seen_positive_zero: bool,
    seen_negative_zero: bool,
}

impl ExactSum {
    fn add(&mut self, value: f64) {
        let (negative, mantissa, shift) = decompose(value);
        if mantissa == 0 {
            if negative {
                self.seen_negative_zero = true;
            } else {
                self.seen_positive_zero = true;
            }
            if !self.seen_nonzero && self.magnitude.is_zero() {
                self.negative = self.seen_negative_zero && !self.seen_positive_zero;
            }
            return;
        }
        self.seen_nonzero = true;
        let mut term = BigUint::default();
        term.add_shifted(mantissa as u128, shift);
        if self.magnitude.is_zero() {
            self.negative = negative;
            self.magnitude = term;
        } else if self.negative == negative {
            self.magnitude.add_assign(&term);
        } else {
            match self.magnitude.compare(&term) {
                std::cmp::Ordering::Greater => self.magnitude.sub_assign(&term),
                std::cmp::Ordering::Less => {
                    term.sub_assign(&self.magnitude);
                    self.magnitude = term;
                    self.negative = negative;
                }
                std::cmp::Ordering::Equal => {
                    self.magnitude = BigUint::default();
                    self.negative = false;
                }
            }
        }
    }

    /// The correctly rounded sum divided by `divisor`.
    fn to_f64(&self, divisor: u64) -> f64 {
        let magnitude = self.magnitude.to_f64(divisor, -1074);
        if self.negative {
            -magnitude
        } else {
            magnitude
        }
    }
}

fn exact_sum(values: &[f64]) -> ExactSum {
    let mut total = ExactSum::default();
    for value in values {
        total.add(*value);
    }
    total
}

/// The arithmetic mean.
pub fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    Some(exact_sum(values).to_f64(values.len() as u64))
}

/// The median (the mean of the two middle values for an even count).
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 0 {
        let pair_sum = sorted[middle - 1] + sorted[middle];
        if pair_sum.is_finite() {
            Some(pair_sum / 2.0)
        } else {
            // Halve before adding so two large finite values do not
            // overflow into an infinite median.
            Some(sorted[middle - 1] / 2.0 + sorted[middle] / 2.0)
        }
    } else {
        Some(sorted[middle])
    }
}

/// The most frequent value (the smallest one wins a tie).
pub fn mode(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut counts: Vec<(f64, usize)> = Vec::new();
    for value in values {
        match counts.iter_mut().find(|(candidate, _)| candidate == value) {
            Some((_, count)) => *count += 1,
            None => counts.push((*value, 1)),
        }
    }
    counts
        .into_iter()
        .max_by(|left, right| {
            left.1.cmp(&right.1).then_with(|| {
                right
                    .0
                    .partial_cmp(&left.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        })
        .map(|(value, _)| value)
}

/// The population standard deviation.
pub fn stddev(values: &[f64]) -> Option<f64> {
    if values.is_empty() || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    // Exact variance from the identity n * sum(x^2) - sum(x)^2 over n^2,
    // with every term an exact integer at the 2^-1074 scale. Centering on
    // a rounded mean first would erase the spacing of nearby large values:
    // [f64::MAX, f64::MAX.next_down()] deviates by half their difference,
    // not by sqrt(2) times that. The integer square root carries 80 extra
    // bits, far past the final rounding.
    let count = values.len() as u64;
    let total = exact_sum(values);
    let mut variance = BigUint::default();
    for value in values {
        let (_, mantissa, shift) = decompose(*value);
        variance.add_shifted((mantissa as u128) * (mantissa as u128), 2 * shift);
    }
    variance.mul_small(count);
    variance.sub_assign(&total.magnitude.square());
    let root = variance.shl(160).isqrt();
    Some(root.to_f64(count, -1074 - 80))
}

/// The sum of the values.
pub fn sum(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Some(values.iter().sum());
    }
    // Overflows to infinity only when the true total does.
    Some(exact_sum(values).to_f64(1))
}

/// Format the answer like upstream: "[locale] function(args) = result".
pub fn format_answer(locale: &str, function: &str, numbers: &[f64], result: f64) -> String {
    let arguments: Vec<String> = numbers
        .iter()
        .map(|value| format_number(*value, locale))
        .collect();
    format!(
        "[{locale}] {function}({}) = {}",
        arguments.join(", "),
        format_number(result, locale)
    )
}

/// Format a number with a decimal comma for the locales that use one.
pub fn format_number(value: f64, locale: &str) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let mut text = format!("{value:.10}");
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if text.is_empty() || text == "-" {
        text = "0".to_string();
    }
    if uses_decimal_comma(locale) {
        text = text.replace('.', ",");
    }
    text
}

fn uses_decimal_comma(locale: &str) -> bool {
    let language = locale.split(['-', '_']).next().unwrap_or("").to_lowercase();
    matches!(
        language.as_str(),
        "de" | "es"
            | "fr"
            | "it"
            | "pt"
            | "ru"
            | "uk"
            | "nl"
            | "pl"
            | "tr"
            | "sv"
            | "da"
            | "fi"
            | "nb"
            | "cs"
            | "sk"
            | "ro"
            | "hu"
            | "el"
            | "bg"
            | "hr"
            | "lt"
            | "lv"
            | "et"
            | "is"
            | "id"
            | "vi"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(locale: &str) -> AnswerContext {
        AnswerContext {
            locale: locale.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn plugin_metadata_matches_upstream() {
        let answerer = Statistics;
        assert_eq!(answerer.id(), "statistics");
        assert_eq!(answerer.name(), "Statistics functions");
        assert_eq!(answerer.keywords(), KEYWORDS);
        assert_eq!(answerer.info().keywords, KEYWORDS);
    }

    #[test]
    fn queries_are_parsed_into_function_and_numbers() {
        assert_eq!(
            parse_query("mean 1 2 3"),
            Some(("mean".to_string(), vec![1.0, 2.0, 3.0]))
        );
        assert_eq!(
            parse_query("AVG 1,5 2.5"),
            Some(("mean".to_string(), vec![1.5, 2.5]))
        );
        assert_eq!(
            parse_query("std 1 2"),
            Some(("stddev".to_string(), vec![1.0, 2.0]))
        );
        assert!(parse_query("mean").is_none());
        assert!(parse_query("mean one two").is_none());
        assert!(parse_query("unknown 1 2").is_none());
    }

    #[test]
    fn the_statistics_functions_are_correct() {
        let values = [1.0, 2.0, 2.0, 3.0, 4.0];
        assert_eq!(mean(&values), Some(2.4));
        assert_eq!(median(&values), Some(2.0));
        assert_eq!(mode(&values), Some(2.0));
        assert_eq!(sum(&values), Some(12.0));
        assert!((stddev(&values).unwrap() - 1.019803902718557).abs() < 1e-12);
        // median of an even count is the mean of the two middle values
        assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), Some(2.5));
        // the smallest value wins a tie of the mode
        assert_eq!(mode(&[2.0, 2.0, 1.0, 1.0]), Some(1.0));
        assert_eq!(mean(&[]), None);
        assert_eq!(mode(&[]), None);
    }

    #[test]
    fn answers_are_formatted_for_the_locale() {
        let answerer = Statistics;
        assert_eq!(
            answerer.answer("mean 1 2 3", &context("en")),
            vec!["[en] mean(1, 2, 3) = 2".to_string()]
        );
        assert_eq!(
            answerer.answer("sum 1,5 1,5", &context("de")),
            vec!["[de] sum(1,5, 1,5) = 3".to_string()]
        );
        assert!(answerer.answer("mean one two", &context("en")).is_empty());
        assert!(answerer.answer("hello 1 2", &context("en")).is_empty());
    }

    #[test]
    fn signed_zero_results_are_order_independent() {
        let positive_zero = 0.0_f64;
        let negative_zero = -0.0_f64;
        for values in [
            [positive_zero, negative_zero],
            [negative_zero, positive_zero],
        ] {
            assert_eq!(sum(&values).unwrap().to_bits(), positive_zero.to_bits());
            assert_eq!(mean(&values).unwrap().to_bits(), positive_zero.to_bits());
        }
        assert_eq!(
            sum(&[negative_zero, negative_zero]).unwrap().to_bits(),
            negative_zero.to_bits()
        );
        assert_eq!(
            mean(&[negative_zero, negative_zero]).unwrap().to_bits(),
            negative_zero.to_bits()
        );
        for values in [[1.0, -1.0, negative_zero], [negative_zero, 1.0, -1.0]] {
            assert_eq!(sum(&values).unwrap().to_bits(), positive_zero.to_bits());
            assert_eq!(mean(&values).unwrap().to_bits(), positive_zero.to_bits());
        }
    }

    #[test]
    fn large_finite_inputs_do_not_overflow_or_lose_small_terms() {
        let x = 1e308;
        // The exact mean is 1 in both orders; a plain sum overflows and
        // normalizing by the largest magnitude drops the 5.0.
        assert_eq!(mean(&[x, x, 5.0, -x, -x]), Some(1.0));
        assert_eq!(mean(&[x, x, -x, -x, 5.0]), Some(1.0));
        assert_eq!(mean(&[x, 5.0, -x]), Some(5.0 / 3.0));
        assert_eq!(sum(&[x, x, -x]), Some(x));
        assert_eq!(sum(&[f64::MAX, f64::MAX]), Some(f64::INFINITY));

        for count in [2, 3, 7] {
            assert_eq!(mean(&vec![f64::MAX; count]), Some(f64::MAX));
            assert_eq!(stddev(&vec![f64::MAX; count]), Some(0.0));
            assert_eq!(mean(&vec![-f64::MAX; count]), Some(-f64::MAX));
            assert_eq!(stddev(&vec![-f64::MAX; count]), Some(0.0));
        }
        assert_eq!(median(&[x, x]), Some(x));
        assert_eq!(median(&[-x, x]), Some(0.0));
        assert_eq!(stddev(&[x, -x]), Some(x));
        let uneven = [x, x, x, x, x, x, x, x, x, -x];
        let deviation = stddev(&uneven).unwrap();
        assert!((deviation / 6e307 - 1.0).abs() < 1e-12);

        // Non-finite direct inputs have no mean or deviation.
        assert_eq!(mean(&[f64::NAN, f64::NAN]), None);
        assert_eq!(stddev(&[f64::NAN, f64::NAN]), None);

        // A genuinely unrepresentable result is not answered at all
        // instead of printing an empty value after the "=".
        let answerer = Statistics;
        assert_eq!(answerer.answer("mean 1e308 1e308", &context("en")).len(), 1);
        assert!(answerer
            .answer("sum 1e308 1e308", &context("en"))
            .is_empty());
    }

    #[test]
    fn cancellation_across_the_split_preserves_the_residual() {
        let b = 2.0_f64.powi(512);
        for a in [1e154, b.next_down(), b, b.next_up()] {
            for i in 0..4 {
                for j in 0..4 {
                    if i == j {
                        continue;
                    }
                    let mut xs = [-a; 4];
                    xs[i] = 2.0 * a;
                    xs[j] = 5.0;
                    assert_eq!(sum(&xs), Some(5.0), "{xs:?}");
                    assert_eq!(mean(&xs), Some(1.25), "{xs:?}");
                }
            }
        }
    }

    #[test]
    fn nearby_large_values_have_the_right_population_deviation() {
        for x in [1e308_f64, f64::MAX] {
            let y = x.next_down();
            let expected = (x - y) / 2.0;
            let got = stddev(&[x, y]).unwrap();
            assert!((got / expected - 1.0).abs() <= 1e-12, "{got} vs {expected}");
        }
    }
}
