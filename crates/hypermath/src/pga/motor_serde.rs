//! Serialization for [`Motor`] as a map from term names to coefficients, such
//! as `{s: 0.92, xy: 0.38}`.
//!
//! Only approximately nonzero terms are serialized. The number of dimensions
//! and parity are inferred when deserializing.

use std::collections::HashMap;

use itertools::Itertools;
use serde::de::Error;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{Axes, Motor, Term};
use crate::Float;

/// Name of the scalar term.
const SCALAR_NAME: &str = "s";

fn axes_name(axes: Axes) -> String {
    if axes == Axes::SCALAR {
        SCALAR_NAME.to_owned()
    } else {
        axes.to_string()
    }
}

/// Parses a term name such as `xy` or `e₀xyz`. Axes must be in canonical
/// order, so that the sign of the coefficient is unambiguous. `e0` is accepted
/// as an alternative spelling of `e₀`.
fn parse_axes(s: &str) -> Option<Axes> {
    if s == SCALAR_NAME {
        return Some(Axes::SCALAR);
    }
    let canonical = s.replace("e0", Axes::NAMES[0]);
    let mut ret = Axes::empty();
    let mut rest = canonical.as_str();
    while !rest.is_empty() {
        let (i, name) = Axes::NAMES
            .iter()
            .find_position(|name| rest.starts_with(**name))?;
        ret |= Axes::from_bits_retain(1 << i);
        rest = &rest[name.len()..];
    }
    (axes_name(ret) == canonical).then_some(ret)
}

impl Serialize for Motor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let terms = self.nonzero_terms().collect_vec();
        let mut map = serializer.serialize_map(Some(terms.len()))?;
        for term in terms {
            map.serialize_entry(&axes_name(term.axes), &term.coef)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Motor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let terms: Vec<Term> = HashMap::<String, Float>::deserialize(deserializer)?
            .into_iter()
            .map(|(name, coef)| match parse_axes(&name) {
                Some(axes) => Ok(Term { coef, axes }),
                None => Err(D::Error::custom(format!("invalid motor term {name:?}"))),
            })
            .try_collect()?;

        let Some(first) = terms.first() else {
            return Err(D::Error::custom("motor must have at least one term"));
        };
        let is_reflection = first.axes.grade() % 2 == 1;
        if terms
            .iter()
            .any(|term| (term.axes.grade() % 2 == 1) != is_reflection)
        {
            return Err(D::Error::custom(
                "motor terms must be all even-grade or all odd-grade",
            ));
        }
        let ndim = terms
            .iter()
            .map(|term| term.axes.min_ndim())
            .max()
            .unwrap_or(0);

        let mut ret = Motor::zero(ndim, is_reflection);
        for term in terms {
            ret += term;
        }
        Ok(ret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_axes() {
        assert_eq!(parse_axes("s"), Some(Axes::SCALAR));
        assert_eq!(parse_axes("xy"), Some(Axes::X | Axes::Y));
        assert_eq!(parse_axes("e0xw"), Some(Axes::E0 | Axes::X | Axes::W));
        assert_eq!(parse_axes("yx"), None);
        assert_eq!(parse_axes("xx"), None);
        assert_eq!(parse_axes("q"), None);
    }
}
