//! The in-memory model of an aggregate (spec section 8.4), shared by the aggregate differential of
//! `ferrobase-data` (`tests/aggregate_differential.rs`) and the property test of live aggregates of
//! `ferrobase-sync` (`tests/aggregates_property.rs`, which includes this file by its path).
//!
//! The model does not use the aggregate code. It takes the rows that the user may read (`Database::query`:
//! the read rule, the masked filter, the projection), groups them and computes each measure in plain Rust:
//! `count` exact; an int `sum` in i128, refused outside ±`MAX_INT`; an int `avg` as the exact sum divided once;
//! a real `sum` and `avg` with a compensated (Neumaier) sum; `min` and `max` by kind (text by bytes, a bool as
//! false before true); nulls ignored; one group `[]` with no `groupBy`; groups in key order, null first; an
//! answer over `MAX_AGGREGATE_BYTES` refused, then more than `MAX_GROUPS` groups, then an overflow.
use std::{cmp::Ordering, collections::BTreeMap};

use ferrobase_data::{
    AggregateFn, AggregateQuery, Group, MAX_AGGREGATE_BYTES, MAX_GROUPS, MAX_INT, Measure, QueryError, Row, Scalar, group_bytes,
};
use proptest::{prelude::*, test_runner::TestCaseError};

/// The relative tolerance of a real `sum` and `avg` (spec section 8.4).
pub const TOLERANCE: f64 = 1e-9;

/// The value of `field` in a projected row: a missing field is null.
pub fn value(row: &Row, field: &str) -> Scalar {
    row.get(field).map_or(Scalar::Null, |value| Scalar::try_from(value).unwrap())
}

/// The order of two values of one field, null first: text by bytes (Rust's `str` order), numbers by
/// value, false before true.
pub fn compare_values(a: &Scalar, b: &Scalar) -> Ordering {
    match (a, b) {
        (Scalar::Null, Scalar::Null) => Ordering::Equal,
        (Scalar::Null, _) => Ordering::Less,
        (_, Scalar::Null) => Ordering::Greater,
        (Scalar::Text(x), Scalar::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Scalar::Int(x), Scalar::Int(y)) => x.cmp(y),
        (Scalar::Real(x), Scalar::Real(y)) => x.partial_cmp(y).unwrap(),
        (Scalar::Bool(x), Scalar::Bool(y)) => x.cmp(y),
        other => panic!("values of two kinds in one field: {other:?}"),
    }
}

/// A sum of reals with Neumaier's compensation.
pub fn compensated_sum(values: &[f64]) -> f64 {
    let (mut sum, mut compensation) = (0.0_f64, 0.0_f64);
    for &x in values {
        let t = sum + x;
        compensation += if sum.abs() >= x.abs() { (sum - t) + x } else { (x - t) + sum };
        sum = t;
    }
    sum + compensation
}

/// One measure's value in the model, and for a real `sum` or `avg` the scale of its tolerance (the sum of
/// the magnitudes of its terms, divided by the count for an `avg`). `Err` holds an int sum outside ±MAX_INT.
pub fn model_measure(measure: &Measure, rows: &[&Row]) -> Result<(Scalar, Option<f64>), ()> {
    let Some(field) = &measure.field else {
        return Ok((Scalar::Int(i64::try_from(rows.len()).unwrap()), None));
    };
    let values: Vec<Scalar> = rows.iter().map(|row| value(row, field)).filter(|value| *value != Scalar::Null).collect();
    let count = i64::try_from(values.len()).unwrap();
    let real = field == "r";
    Ok(match measure.function {
        AggregateFn::Count => (Scalar::Int(count), None),
        _ if values.is_empty() => (Scalar::Null, None),
        AggregateFn::Sum | AggregateFn::Avg if real => {
            let reals: Vec<f64> = values.iter().map(|v| if let Scalar::Real(x) = v { *x } else { panic!("{v:?}") }).collect();
            let sum = compensated_sum(&reals);
            let scale = reals.iter().map(|x| x.abs()).sum::<f64>();
            #[expect(clippy::cast_precision_loss, reason = "at most 24 rows")]
            let n = count as f64;
            if measure.function == AggregateFn::Sum { (Scalar::Real(sum), Some(scale)) } else { (Scalar::Real(sum / n), Some(scale / n)) }
        }
        AggregateFn::Sum | AggregateFn::Avg => {
            let sum: i128 = values.iter().map(|v| if let Scalar::Int(x) = v { i128::from(*x) } else { panic!("{v:?}") }).sum();
            if measure.function == AggregateFn::Sum {
                if sum.abs() > i128::from(MAX_INT) {
                    return Err(());
                }
                (Scalar::Int(i64::try_from(sum).unwrap()), None)
            } else {
                // The exact sum, divided once.
                #[expect(clippy::cast_precision_loss, reason = "the model rounds the exact sum once, as SQLite's CAST does")]
                let mean = sum as f64 / count as f64;
                (Scalar::Real(mean), None)
            }
        }
        AggregateFn::Min => (values.iter().min_by(|a, b| compare_values(a, b)).cloned().unwrap(), None),
        AggregateFn::Max => (values.iter().max_by(|a, b| compare_values(a, b)).cloned().unwrap(), None),
    })
}

/// A model group: its key, and each measure's value and tolerance scale.
pub type ModelGroup = (Vec<Scalar>, BTreeMap<String, (Scalar, Option<f64>)>);

/// The model's answer: the groups, or the error.
pub fn model(rows: &[Row], query: &AggregateQuery) -> Result<Vec<ModelGroup>, QueryError> {
    let mut grouped: Vec<(Vec<Scalar>, Vec<&Row>)> = Vec::new();
    if query.group_by.is_empty() {
        grouped.push((Vec::new(), rows.iter().collect()));
    } else {
        for row in rows {
            let key: Vec<Scalar> = query.group_by.iter().map(|field| value(row, field)).collect();
            match grouped.iter_mut().find(|(other, _)| *other == key) {
                Some((_, members)) => members.push(row),
                None => grouped.push((key, vec![row])),
            }
        }
    }
    grouped.sort_by(|(a, _), (b, _)| a.iter().zip(b).map(|(x, y)| compare_values(x, y)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal));
    // Which error wins when several apply, in the server's order (spec section 8.3):
    // 1. SQLite's "integer overflow" (a running int `SUM` leaves i64), at the group where it happens, as the server
    //    reads the groups in order: `aggregate_overflow`, naming the first `sum` or `avg` of an int field;
    // 2. the byte cap, counted after each group as it is read: `too_many_groups` ("the answer ... is too large");
    // 3. after the read of at most `MAX_GROUPS + 1` groups, more than `MAX_GROUPS` groups: `too_many_groups`;
    // 4. last, the `MAX_INT` check of an int `sum`: `aggregate_overflow`, naming the first measure in group order,
    //    then measure order.
    // The model takes a group's running total to leave i64 when its exact sum is outside i64 (a running total
    // can leave it while the exact sum fits, in an order of the rows that the model does not know; the tests
    // keep their sums far from that). It takes a field to be an int field when a row holds an int in it.
    let int_sum_measure = query
        .measures
        .iter()
        .find(|measure| {
            matches!(measure.function, AggregateFn::Sum | AggregateFn::Avg)
                && measure.field.as_ref().is_some_and(|field| rows.iter().any(|row| matches!(value(row, field), Scalar::Int(_))))
        })
        .map(|measure| measure.name.clone());
    let mut out = Vec::new();
    let mut overflow = None;
    let mut bytes = 0_usize;
    for (key, members) in grouped.iter().take(MAX_GROUPS + 1) {
        if let Some(name) = &int_sum_measure {
            let leaves_i64 =
                query.measures.iter().filter(|measure| matches!(measure.function, AggregateFn::Sum | AggregateFn::Avg)).any(|measure| {
                    let Some(field) = &measure.field else { return false };
                    let sum: i128 = members
                        .iter()
                        .filter_map(|row| if let Scalar::Int(x) = value(row, field) { Some(i128::from(x)) } else { None })
                        .sum();
                    i64::try_from(sum).is_err()
                });
            if leaves_i64 {
                return Err(QueryError::AggregateOverflow { measure: name.clone() });
            }
        }
        let mut values = BTreeMap::new();
        for measure in &query.measures {
            let value = model_measure(measure, members).unwrap_or_else(|()| {
                overflow = overflow.clone().or_else(|| Some(measure.name.clone()));
                (Scalar::Null, None)
            });
            values.insert(measure.name.clone(), value);
        }
        let group = Group { key: key.clone(), values: values.iter().map(|(name, (value, _))| (name.clone(), value.clone())).collect() };
        let Some(size) = group_bytes(&group, MAX_AGGREGATE_BYTES.saturating_sub(bytes)) else {
            return Err(QueryError::AggregateTooLarge { limit: MAX_AGGREGATE_BYTES });
        };
        bytes = bytes.saturating_add(size).saturating_add(1);
        out.push((key.clone(), values));
    }
    if grouped.len() > MAX_GROUPS {
        return Err(QueryError::TooManyGroups { limit: MAX_GROUPS });
    }
    if let Some(measure) = overflow {
        return Err(QueryError::AggregateOverflow { measure });
    }
    Ok(out)
}

/// The server's groups equal the model's: keys exactly, values exactly except a real `sum` or `avg`.
pub fn same(actual: &[Group], expected: &[ModelGroup]) -> Result<(), TestCaseError> {
    let keys = |groups: &[Group]| groups.iter().map(|group| group.key.clone()).collect::<Vec<_>>();
    prop_assert_eq!(keys(actual), expected.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>());
    for (group, (_, values)) in actual.iter().zip(expected) {
        prop_assert_eq!(group.values.keys().collect::<Vec<_>>(), values.keys().collect::<Vec<_>>());
        for (name, (want, scale)) in values {
            let got = &group.values[name];
            match (got, want, scale) {
                (Scalar::Real(x), Scalar::Real(y), Some(scale)) => {
                    prop_assert!(
                        (x - y).abs() <= TOLERANCE * scale,
                        "{} of group {:?}: {} against {} (scale {})",
                        name,
                        group.key,
                        x,
                        y,
                        scale
                    );
                }
                _ => prop_assert_eq!(got, want, "{} of group {:?}", name, group.key),
            }
        }
    }
    Ok(())
}
