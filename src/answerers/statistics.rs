//! Statistics answerer, ported from upstream's 'searx/answerers/statistics.py'.
//!
//! Upstream reads the numbers with Babel ('babel.numbers.parse_decimal') and
//! formats the answer with Babel, too.  This port parses with Rust's
//! 'str::parse' (a comma is accepted as the decimal separator) and formats the
//! numbers itself, so grouping separators of a locale ("1.000,5") are not
//! understood - a documented simplification.

use std::cmp::Ordering;

use num_bigint::{BigInt, BigUint, Sign};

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

/// A finite f64 is an integer multiple of the smallest subnormal, 2^-1074.
/// Decode its signed significand and the shift in those units. The hidden
/// bit only exists for normal numbers.
fn parts(value: f64) -> (i64, u32) {
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as u32;
    let fraction = (bits & ((1 << 52) - 1)) as i64;
    let significand = if exponent == 0 {
        fraction
    } else {
        fraction | (1 << 52)
    };
    let signed = if value.is_sign_negative() {
        -significand
    } else {
        significand
    };
    (signed, exponent.saturating_sub(1))
}

/// Round a nonnegative result once, including subnormal values. `whole` is
/// the floor in units of 2^-1074. Compare the exact value to the midpoint
/// between adjacent floats, expressed in half-units so it is an integer.
fn round_magnitude(whole: BigUint, compare_midpoint: impl FnOnce(BigUint) -> Ordering) -> f64 {
    let shift = whole.bits().saturating_sub(53);
    if shift > 2045 {
        return f64::INFINITY;
    }
    let lower = u64::try_from(whole >> shift).expect("at most 53 bits");
    let midpoint = BigUint::from(2 * lower + 1) << shift;
    let round_up = match compare_midpoint(midpoint) {
        Ordering::Greater => true,
        Ordering::Equal => lower & 1 != 0,
        Ordering::Less => false,
    };
    // For normal values the leading bit supplies the exponent bias of one.
    // Addition carries into the next exponent, including overflow to infinity.
    f64::from_bits((shift << 52) + lower + u64::from(round_up))
}

fn rounded_sum(values: &[f64], divisor: u64) -> f64 {
    let total: BigInt = values
        .iter()
        .map(|&value| {
            let (mantissa, shift) = parts(value);
            BigInt::from(mantissa) << shift
        })
        .sum();
    // Exact cancellation and mixed zeros give +0. Only all -0 inputs give -0.
    if total.sign() == Sign::NoSign {
        return if values.iter().all(|&v| v.to_bits() == (-0.0_f64).to_bits()) {
            -0.0
        } else {
            0.0
        };
    }
    let magnitude = total.magnitude();
    let result = round_magnitude(magnitude / divisor, |mid| {
        (magnitude << 1_u32).cmp(&(mid * divisor))
    });
    if total.sign() == Sign::Minus {
        -result
    } else {
        result
    }
}

/// The arithmetic mean.
pub fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    Some(rounded_sum(values, values.len() as u64))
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
    // Population variance = (n * sum(x²) - sum(x)²) / n². Keep both
    // moments exact, including for adjacent floats near f64::MAX.
    let count = values.len() as u64;
    let mut total = BigInt::default();
    let mut squares = BigUint::default();
    for &value in values {
        let (mantissa, shift) = parts(value);
        total += BigInt::from(mantissa) << shift;
        let magnitude = u128::from(mantissa.unsigned_abs());
        squares += BigUint::from(magnitude * magnitude) << (2 * shift);
    }
    let variance = squares * count - total.magnitude().pow(2);
    // The integer root identifies the lower float. Compare squared values
    // to decide rounding without approximating the fractional part of sqrt.
    Some(round_magnitude(variance.sqrt() / count, |mid| {
        (variance << 2_u32).cmp(&(mid * count).pow(2))
    }))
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
    Some(rounded_sum(values, 1))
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
    fn rounding_handles_subnormal_ties_and_exponent_boundaries() {
        let tiny = f64::from_bits(1);
        for (a, b, expected) in [
            (0.0, tiny, 0.0),
            (tiny, 2.0 * tiny, 2.0 * tiny),
            (
                f64::MIN_POSITIVE.next_down(),
                f64::MIN_POSITIVE,
                f64::MIN_POSITIVE,
            ),
            (1.0, 1.0_f64.next_up(), 1.0),
            (2.0_f64.next_down(), 2.0, 2.0),
        ] {
            assert_eq!(mean(&[a, b]), Some(expected));
            // For two values the population deviation is half their distance.
            assert_eq!(stddev(&[-a, b]), Some(expected));
        }
        assert_eq!(mean(&[-tiny, 0.0]).unwrap().to_bits(), (-0.0_f64).to_bits());
        assert_eq!(sum(&[f64::MAX, tiny]), Some(f64::MAX));
        assert_eq!(sum(&[f64::MAX, 2.0_f64.powi(970)]), Some(f64::INFINITY));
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
        assert!(
            answerer
                .answer("sum 1e308 1e308", &context("en"))
                .is_empty()
        );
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
