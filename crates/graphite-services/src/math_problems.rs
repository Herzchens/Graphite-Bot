//! Math Rush problem profiles (Spec §93.16). Every answer is a whole number chosen first, so the
//! statement is true by construction; the tests solve each statement again from its text.
//!
//! PROPOSED: the profile weights below, which make a slower profile reach a pay band with fewer
//! answers.

use graphite_core::{DomainRng, OperationId, RootSeed};
use uuid::Uuid;

use crate::math_rush::MathRushError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MathProfile {
    Arithmetic,
    Fractions,
    Decimals,
    Percentages,
    Ratios,
    Powers,
    Algebra,
    Systems,
    Sequences,
    Geometry,
    NumberTheory,
    Combinatorics,
    Logic,
    Physics,
    Chemistry,
}

impl MathProfile {
    pub const ALL: [Self; 15] = [
        Self::Arithmetic,
        Self::Fractions,
        Self::Decimals,
        Self::Percentages,
        Self::Ratios,
        Self::Powers,
        Self::Algebra,
        Self::Systems,
        Self::Sequences,
        Self::Geometry,
        Self::NumberTheory,
        Self::Combinatorics,
        Self::Logic,
        Self::Physics,
        Self::Chemistry,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Arithmetic => "arithmetic",
            Self::Fractions => "fractions",
            Self::Decimals => "decimals",
            Self::Percentages => "percentages",
            Self::Ratios => "ratios",
            Self::Powers => "powers",
            Self::Algebra => "algebra",
            Self::Systems => "systems",
            Self::Sequences => "sequences",
            Self::Geometry => "geometry",
            Self::NumberTheory => "numbers",
            Self::Combinatorics => "combinatorics",
            Self::Logic => "logic",
            Self::Physics => "physics",
            Self::Chemistry => "chemistry",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|profile| profile.name() == text)
    }

    pub(crate) const fn code(self) -> i16 {
        self as i16
    }

    pub(crate) fn from_code(code: i16) -> Option<Self> {
        Self::ALL.get(usize::try_from(code).ok()?).copied()
    }

    /// Tenths of an arithmetic answer that one correct answer is worth.
    pub(crate) const fn weight(self) -> i32 {
        match self {
            Self::Arithmetic | Self::Chemistry => 10,
            Self::Fractions | Self::Percentages | Self::Powers | Self::Logic => 12,
            Self::Decimals | Self::Ratios | Self::Geometry | Self::Physics => 13,
            Self::Algebra | Self::Sequences => 15,
            Self::NumberTheory | Self::Combinatorics => 17,
            Self::Systems => 20,
        }
    }
}

const POWERS: [&str; 10] = ["⁰", "¹", "²", "³", "⁴", "⁵", "⁶", "⁷", "⁸", "⁹"];

/// `(equation with x for one coefficient, x)`.
const EQUATIONS: [(&str, i64); 24] = [
    ("x H₂ + O₂ → 2 H₂O", 2),
    ("2 H₂ + O₂ → x H₂O", 2),
    ("N₂ + x H₂ → 2 NH₃", 3),
    ("N₂ + 3 H₂ → x NH₃", 2),
    ("CH₄ + x O₂ → CO₂ + 2 H₂O", 2),
    ("C₃H₈ + x O₂ → 3 CO₂ + 4 H₂O", 5),
    ("C₃H₈ + 5 O₂ → x CO₂ + 4 H₂O", 3),
    ("C₃H₈ + 5 O₂ → 3 CO₂ + x H₂O", 4),
    ("4 Fe + x O₂ → 2 Fe₂O₃", 3),
    ("x Fe + 3 O₂ → 2 Fe₂O₃", 4),
    ("x Al + 3 O₂ → 2 Al₂O₃", 4),
    ("4 Al + x O₂ → 2 Al₂O₃", 3),
    ("x Na + Cl₂ → 2 NaCl", 2),
    ("2 KClO₃ → 2 KCl + x O₂", 3),
    ("x KClO₃ → 2 KCl + 3 O₂", 2),
    ("2 H₂O₂ → x H₂O + O₂", 2),
    ("6 CO₂ + x H₂O → C₆H₁₂O₆ + 6 O₂", 6),
    ("C₆H₁₂O₆ → x C₂H₅OH + 2 CO₂", 2),
    ("Fe₂O₃ + x CO → 2 Fe + 3 CO₂", 3),
    ("Fe₂O₃ + 3 CO → x Fe + 3 CO₂", 2),
    ("x C₂H₆ + 7 O₂ → 4 CO₂ + 6 H₂O", 2),
    ("2 C₂H₆ + x O₂ → 4 CO₂ + 6 H₂O", 7),
    ("CaCO₃ + x HCl → CaCl₂ + H₂O + CO₂", 2),
    ("P₄ + x O₂ → 2 P₂O₅", 5),
];

struct Numbers(DomainRng);

impl Numbers {
    /// A number in `low..=high`.
    fn pick(&mut self, low: i64, high: i64) -> Result<i64, MathRushError> {
        let span = u64::try_from(high - low + 1).map_err(|_| MathRushError::InvalidStoredState)?;
        self.0
            .sample_uniform_below(span)
            .ok()
            .and_then(|value| i64::try_from(value).ok())
            .map(|value| low + value)
            .ok_or(MathRushError::InvalidStoredState)
    }

    fn of<T: Copy>(&mut self, list: &[T]) -> Result<T, MathRushError> {
        let last = i64::try_from(list.len()).map_err(|_| MathRushError::InvalidStoredState)? - 1;
        let index =
            usize::try_from(self.pick(0, last)?).map_err(|_| MathRushError::InvalidStoredState)?;
        list.get(index)
            .copied()
            .ok_or(MathRushError::InvalidStoredState)
    }
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn power(base: i64, exponent: i64) -> i64 {
    (0..exponent).fold(1, |value, _| value * base)
}

/// `(statement, answer)` of problem `index`.
pub(crate) fn problem(
    profile: MathProfile,
    seed: RootSeed,
    player_id: Uuid,
    index: i32,
) -> Result<(String, i64), MathRushError> {
    // Arithmetic keeps the domain it had before there were profiles, so live runs do not change.
    let domain = match profile {
        MathProfile::Arithmetic => format!("minigame.math.v1.{index}"),
        other => format!("minigame.math.v2.{}.{index}", other.name()),
    };
    let mut n = Numbers(DomainRng::derive(
        seed,
        OperationId::from_uuid(player_id),
        &domain,
    ));
    Ok(match profile {
        MathProfile::Arithmetic => match n.pick(0, 2)? {
            0 => {
                let (left, right) = (n.pick(10, 99)?, n.pick(10, 99)?);
                (format!("{left} + {right}"), left + right)
            }
            1 => {
                let (answer, right) = (n.pick(10, 99)?, n.pick(10, 99)?);
                (format!("{} - {right}", answer + right), answer)
            }
            _ => {
                let (left, right) = (n.pick(3, 12)?, n.pick(3, 19)?);
                (format!("{left} × {right}"), left * right)
            }
        },
        MathProfile::Fractions => {
            let below = n.pick(3, 9)?;
            let above = n.pick(2, below - 1)?;
            let share = n.pick(3, 15)?;
            (
                format!("{above}/{below} × {}", below * share),
                above * share,
            )
        }
        MathProfile::Decimals => {
            let (text, above, below) = n.of(&[
                ("0.5", 1, 2),
                ("0.25", 1, 4),
                ("0.75", 3, 4),
                ("0.2", 1, 5),
                ("0.4", 2, 5),
                ("1.5", 3, 2),
                ("2.5", 5, 2),
                ("1.25", 5, 4),
            ])?;
            let share = n.pick(3, 18)?;
            (format!("{text} × {}", below * share), above * share)
        }
        MathProfile::Percentages => {
            let percent = n.pick(1, 19)? * 5;
            let share = 100 / gcd(percent, 100);
            let whole = share * n.pick(1, (400 / share).max(1))?;
            (format!("{percent}% × {whole}"), percent * whole / 100)
        }
        MathProfile::Ratios => {
            let (left, answer, scale) = (n.pick(2, 9)?, n.pick(3, 15)?, n.pick(2, 9)?);
            (
                format!("{left} : {answer} = {} : x, x = ?", left * scale),
                answer * scale,
            )
        }
        MathProfile::Powers => match n.pick(0, 2)? {
            0 => {
                let root = n.pick(4, 25)?;
                (format!("√{}", root * root), root)
            }
            1 => {
                let base = n.pick(11, 25)?;
                (format!("{base}²"), base * base)
            }
            _ => {
                let base = n.pick(2, 5)?;
                let exponent = n.pick(3, if base == 2 { 9 } else { 4 })?;
                let sign = usize::try_from(exponent)
                    .ok()
                    .and_then(|exponent| POWERS.get(exponent))
                    .ok_or(MathRushError::InvalidStoredState)?;
                (format!("{base}{sign}"), power(base, exponent))
            }
        },
        MathProfile::Algebra => {
            let (factor, answer, extra) = (n.pick(2, 12)?, n.pick(2, 15)?, n.pick(1, 40)?);
            (
                format!("{factor}x + {extra} = {}, x = ?", factor * answer + extra),
                answer,
            )
        }
        MathProfile::Systems => {
            let other = n.pick(1, 20)?;
            let answer = other + n.pick(1, 20)?;
            (
                format!(
                    "x + y = {}, x - y = {}, x = ?",
                    answer + other,
                    answer - other
                ),
                answer,
            )
        }
        MathProfile::Sequences => {
            let first = n.pick(1, 12)?;
            let terms: Vec<i64> = match n.pick(0, 2)? {
                0 => {
                    let step = n.pick(3, 17)?;
                    (0..5).map(|index| first + step * index).collect()
                }
                1 => {
                    let factor = n.pick(2, 3)?;
                    (0..5).map(|index| first * power(factor, index)).collect()
                }
                // The step grows by the same amount each time.
                _ => {
                    let (step, growth) = (n.pick(1, 6)?, n.pick(1, 4)?);
                    (0..5)
                        .map(|index| first + step * index + growth * index * (index - 1) / 2)
                        .collect()
                }
            };
            (
                format!("{}, {}, {}, {}, ?", terms[0], terms[1], terms[2], terms[3]),
                terms[4],
            )
        }
        MathProfile::Geometry => match n.pick(0, 2)? {
            0 => {
                let (first, second) = (n.pick(5, 17)? * 5, n.pick(3, 17)? * 5);
                (
                    format!("△ {first}°, {second}°, x°, x = ?"),
                    180 - first - second,
                )
            }
            1 => {
                let (width, height) = (n.pick(4, 15)?, n.pick(4, 15)?);
                (format!("▭ {width} × {height}, P = ?"), 2 * (width + height))
            }
            _ => {
                let ((a, b, c), scale) = (
                    n.of(&[(3, 4, 5), (5, 12, 13), (8, 15, 17), (7, 24, 25)])?,
                    n.pick(1, 4)?,
                );
                (
                    format!("⊿ {}² + {}² = c², c = ?", a * scale, b * scale),
                    c * scale,
                )
            }
        },
        MathProfile::NumberTheory => match n.pick(0, 2)? {
            0 => {
                let (common, left, right) = (n.pick(2, 15)?, n.pick(2, 9)?, n.pick(2, 9)?);
                let (left, right) = (common * left, common * right);
                (format!("gcd({left}, {right})"), gcd(left, right))
            }
            1 => {
                let (left, right) = (n.pick(4, 15)?, n.pick(4, 15)?);
                (
                    format!("lcm({left}, {right})"),
                    left * right / gcd(left, right),
                )
            }
            _ => {
                let (value, modulus) = (n.pick(50, 250)?, n.pick(6, 13)?);
                (format!("{value} mod {modulus}"), value % modulus)
            }
        },
        MathProfile::Combinatorics => {
            let total = n.pick(4, 9)?;
            let chosen = n.pick(2, 3)?;
            let ordered = (0..chosen).fold(1, |value, index| value * (total - index));
            if n.pick(0, 1)? == 0 {
                (format!("P({total}, {chosen})"), ordered)
            } else {
                (
                    format!("C({total}, {chosen})"),
                    ordered / if chosen == 3 { 6 } else { 2 },
                )
            }
        }
        MathProfile::Logic => {
            let (left, right) = (n.pick(1, 31)?, n.pick(1, 31)?);
            match n.pick(0, 2)? {
                0 => (format!("{left} AND {right}"), left & right),
                1 => (format!("{left} OR {right}"), left | right),
                _ => (format!("{left} XOR {right}"), left ^ right),
            }
        }
        MathProfile::Physics => match n.pick(0, 2)? {
            0 => {
                let (mass, acceleration) = (n.pick(2, 15)?, n.pick(2, 12)?);
                (
                    format!("m = {mass} kg, a = {acceleration} m/s², F = ? N"),
                    mass * acceleration,
                )
            }
            1 => {
                let (speed, time) = (n.pick(3, 25)?, n.pick(3, 12)?);
                (
                    format!("s = {} m, t = {time} s, v = ? m/s", speed * time),
                    speed,
                )
            }
            _ => {
                let (current, resistance) = (n.pick(2, 12)?, n.pick(2, 15)?);
                (
                    format!("I = {current} A, R = {resistance} Ω, U = ? V"),
                    current * resistance,
                )
            }
        },
        MathProfile::Chemistry => {
            let (equation, answer) = n.of(&EQUATIONS)?;
            (format!("{equation}, x = ?"), answer)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every number in the text, in order.
    fn numbers(text: &str) -> Vec<f64> {
        text.split(|c: char| !c.is_ascii_digit() && c != '.')
            .filter_map(|part| part.parse().ok())
            .collect()
    }

    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-6
    }

    /// Checks an answer against the text alone, without the generator's numbers.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn holds(profile: MathProfile, text: &str, answer: i64) -> bool {
        let n = numbers(text);
        let x = answer as f64;
        match profile {
            MathProfile::Arithmetic => match text.split(' ').nth(1) {
                Some("+") => close(x, n[0] + n[1]),
                Some("-") => close(x + n[1], n[0]),
                _ => close(x, n[0] * n[1]),
            },
            MathProfile::Fractions => close(x * n[1], n[0] * n[2]),
            MathProfile::Decimals => close(x, n[0] * n[1]),
            MathProfile::Percentages => close(x * 100.0, n[0] * n[1]),
            MathProfile::Ratios => close(n[0] * x, n[1] * n[2]),
            MathProfile::Powers => {
                if text.starts_with('√') {
                    close(x * x, n[0])
                } else {
                    let exponent = POWERS.iter().position(|p| text.ends_with(p)).unwrap();
                    close(x, n[0].powi(i32::try_from(exponent).unwrap()))
                }
            }
            MathProfile::Algebra => close(n[0] * x + n[1], n[2]),
            MathProfile::Systems => {
                let y = n[0] - x;
                close(x - y, n[1])
            }
            MathProfile::Sequences => {
                let steps = [n[1] - n[0], n[2] - n[1], n[3] - n[2], x - n[3]];
                let growth = steps[1] - steps[0];
                let even = steps
                    .windows(2)
                    .all(|pair| close(pair[1] - pair[0], growth));
                let ratio = n[1] / n[0];
                even || [(n[1], n[2]), (n[2], n[3]), (n[3], x)]
                    .iter()
                    .all(|(a, b)| close(b / a, ratio))
            }
            MathProfile::Geometry => match text.chars().next() {
                Some('△') => answer > 0 && close(n[0] + n[1] + x, 180.0),
                Some('▭') => close(x, n[0] + n[1] + n[0] + n[1]),
                _ => close(x * x, n[0] * n[0] + n[1] * n[1]),
            },
            MathProfile::NumberTheory => {
                let (a, b) = (n[0] as i64, n[1] as i64);
                if text.starts_with("gcd") {
                    (1..=a).rev().find(|d| a % d == 0 && b % d == 0) == Some(answer)
                } else if text.starts_with("lcm") {
                    (1..=a * b).find(|m| m % a == 0 && m % b == 0) == Some(answer)
                } else {
                    (0..b).contains(&answer) && (a - answer) % b == 0
                }
            }
            MathProfile::Combinatorics => {
                // Counts the selections one by one.
                let (total, chosen) = (n[0] as u32, n[1] as u32);
                let sets = (0_u32..1 << total)
                    .filter(|set| set.count_ones() == chosen)
                    .count();
                let orders = if text.starts_with('P') {
                    (1..=chosen).product::<u32>() as usize
                } else {
                    1
                };
                usize::try_from(answer) == Ok(sets * orders)
            }
            MathProfile::Logic => {
                let (a, b) = (n[0] as i64, n[1] as i64);
                (0..6).all(|bit| {
                    let (a, b, c) = (a >> bit & 1 == 1, b >> bit & 1 == 1, answer >> bit & 1 == 1);
                    c == match text.split(' ').nth(1) {
                        Some("AND") => a && b,
                        Some("OR") => a || b,
                        _ => a != b,
                    }
                })
            }
            MathProfile::Physics => {
                if text.starts_with('s') {
                    close(x * n[1], n[0])
                } else {
                    close(x, n[0] * n[1])
                }
            }
            MathProfile::Chemistry => balanced(text, answer),
        }
    }

    /// Counts the atoms on both sides.
    fn balanced(text: &str, answer: i64) -> bool {
        let equation = text.strip_suffix(", x = ?").unwrap();
        let (left, right) = equation.split_once(" → ").unwrap();
        let count = |side: &str| {
            let mut atoms = std::collections::BTreeMap::new();
            for part in side.split(" + ") {
                let (factor, formula) = match part.split_once(' ') {
                    Some(("x", formula)) => (answer, formula),
                    Some((factor, formula)) => (factor.parse().unwrap(), formula),
                    None => (1, part),
                };
                let letters: Vec<char> = formula.chars().collect();
                let mut at = 0;
                while at < letters.len() {
                    let mut name = letters[at].to_string();
                    at += 1;
                    while at < letters.len() && letters[at].is_ascii_lowercase() {
                        name.push(letters[at]);
                        at += 1;
                    }
                    let mut amount = 0;
                    while let Some(digit) = letters
                        .get(at)
                        .and_then(|c| "₀₁₂₃₄₅₆₇₈₉".chars().position(|d| d == *c))
                    {
                        amount = amount * 10 + i64::try_from(digit).unwrap();
                        at += 1;
                    }
                    *atoms.entry(name).or_insert(0) += factor * amount.max(1);
                }
            }
            atoms
        };
        count(left) == count(right)
    }

    #[test]
    fn every_profile_states_problems_whose_answer_can_be_solved_again() {
        let seed = RootSeed::from_bytes([7; 32]);
        for profile in MathProfile::ALL {
            let mut different = std::collections::HashSet::new();
            for index in 0..400 {
                let (text, answer) = problem(profile, seed, Uuid::nil(), index).unwrap();
                assert!(
                    holds(profile, &text, answer),
                    "{profile:?}: {text} = {answer}"
                );
                assert_eq!(
                    problem(profile, seed, Uuid::nil(), index).unwrap(),
                    (text.clone(), answer)
                );
                different.insert(text);
            }
            assert!(different.len() >= 20, "{profile:?}: {}", different.len());
            assert_eq!(MathProfile::parse(profile.name()), Some(profile));
            assert_eq!(MathProfile::from_code(profile.code()), Some(profile));
        }
    }

    #[test]
    fn every_equation_balances_with_its_answer_and_no_other() {
        for (equation, answer) in EQUATIONS {
            let text = format!("{equation}, x = ?");
            assert!(balanced(&text, answer), "{equation}");
            assert!(!balanced(&text, answer + 1), "{equation}");
        }
    }
}
