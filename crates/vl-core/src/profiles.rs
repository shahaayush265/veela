//! Conditional Auto-Profiles (`~/.config/veela/profiles.toml`) evaluated over [`PropertyStore`].

use crate::props::{PropertyStore, PropertyValue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A single declarative auto-profile rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoProfile {
    pub name: String,
    pub condition: String,
    #[serde(default)]
    pub apply: BTreeMap<String, PropertyValue>,
}

/// Evaluates lightweight boolean/comparison conditions over a [`PropertyStore`].
pub fn eval_condition(expr: &str, store: &PropertyStore) -> bool {
    expr.split("||").any(|or_branch| {
        or_branch
            .split("&&")
            .all(|atom| eval_atom(atom.trim(), store))
    })
}

fn eval_atom(atom: &str, store: &PropertyStore) -> bool {
    if atom.is_empty() {
        return false;
    }
    if let Some((path, rest)) = atom.split_once(".matches(") {
        let needle = rest
            .trim_end_matches(')')
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_ascii_lowercase();
        return store
            .get(path.trim())
            .and_then(|v| v.as_str().map(|s| s.to_ascii_lowercase().contains(&needle)))
            .unwrap_or(false);
    }
    for (op, cmp) in [
        (">=", Op::Ge),
        ("<=", Op::Le),
        ("==", Op::Eq),
        ("!=", Op::Ne),
        (">", Op::Gt),
        ("<", Op::Lt),
    ] {
        if let Some((lhs, rhs)) = atom.split_once(op) {
            let Some(lv) = store.get(lhs.trim()) else {
                return false;
            };
            let rv = parse_literal(rhs.trim());
            return compare_values(&lv, &rv, cmp);
        }
    }
    store.get(atom).and_then(|v| v.as_bool()).unwrap_or(false)
}

#[derive(Clone, Copy)]
enum Op {
    Ge,
    Le,
    Eq,
    Ne,
    Gt,
    Lt,
}

fn parse_literal(s: &str) -> PropertyValue {
    if s.eq_ignore_ascii_case("true") {
        PropertyValue::Bool(true)
    } else if s.eq_ignore_ascii_case("false") {
        PropertyValue::Bool(false)
    } else if let Ok(i) = s.parse::<i64>() {
        PropertyValue::Int(i)
    } else if let Ok(f) = s.parse::<f64>() {
        PropertyValue::Float(f)
    } else {
        PropertyValue::String(s.trim_matches('"').trim_matches('\'').to_string())
    }
}

fn compare_values(a: &PropertyValue, b: &PropertyValue, op: Op) -> bool {
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
        return match op {
            Op::Ge => fa >= fb,
            Op::Le => fa <= fb,
            Op::Eq => (fa - fb).abs() < f64::EPSILON,
            Op::Ne => (fa - fb).abs() >= f64::EPSILON,
            Op::Gt => fa > fb,
            Op::Lt => fa < fb,
        };
    }
    match op {
        Op::Eq => a == b,
        Op::Ne => a != b,
        _ => false,
    }
}

/// Evaluates all auto-profiles and returns matching profile names in declaration order.
pub fn matching_profiles<'a>(
    profiles: &'a [AutoProfile],
    store: &PropertyStore,
) -> Vec<&'a AutoProfile> {
    profiles
        .iter()
        .filter(|p| eval_condition(&p.condition, store))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{AutoProfile, eval_condition, matching_profiles};
    use crate::props::{PropertyStore, PropertyValue};
    use std::collections::BTreeMap;

    #[test]
    fn evaluates_numeric_bool_and_match_conditions() {
        let store = PropertyStore::new();
        store.set("media.video.height", PropertyValue::Int(2160));
        store.set("media.video.hdr", PropertyValue::Bool(true));
        store.set(
            "media.path",
            PropertyValue::String("/shows/Anime/ep01.mkv".into()),
        );

        assert!(eval_condition(
            "media.video.height >= 2160 && media.video.hdr == true",
            &store
        ));
        assert!(eval_condition("media.path.matches(\"anime\")", &store));
        assert!(!eval_condition("media.video.height < 1080", &store));

        let profiles = vec![AutoProfile {
            name: "4k-hdr".into(),
            condition: "media.video.height >= 2160 && media.video.hdr == true".into(),
            apply: BTreeMap::new(),
        }];
        let matched = matching_profiles(&profiles, &store);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "4k-hdr");
    }
}
