//! The tables of the harness: for each configuration and each number, the median of the runs and the
//! range (lowest to highest). No number is checked against a limit: a human reads them.
use std::collections::BTreeMap;

/// The numbers of one run of one configuration.
pub type Numbers = BTreeMap<String, f64>;

/// The median and the range of one number over the runs.
fn summary(values: &mut [f64]) -> String {
    values.sort_by(f64::total_cmp);
    let median = if values.len() % 2 == 1 {
        values[values.len() / 2]
    } else {
        f64::midpoint(values[values.len() / 2 - 1], values[values.len() / 2])
    };
    let (low, high) = (values[0], values[values.len() - 1]);
    if (high - low).abs() < f64::EPSILON { number(median) } else { format!("{} ({}–{})", number(median), number(low), number(high)) }
}

fn number(value: f64) -> String {
    if value.abs() >= 100.0 || value.fract().abs() < f64::EPSILON { format!("{value:.0}") } else { format!("{value:.2}") }
}

/// Prints one Markdown table: one row for each configuration, one column for each of `columns`.
pub fn table(title: &str, columns: &[&str], rows: &[(String, Vec<Numbers>)]) {
    println!("\n### {title}\n");
    println!("| Configuration | Runs | {} |", columns.join(" | "));
    println!("|---|---|{}", "---|".repeat(columns.len()));
    for (name, runs) in rows {
        let cells: Vec<String> = columns
            .iter()
            .map(|column| {
                let mut values: Vec<f64> = runs.iter().filter_map(|run| run.get(*column).copied()).collect();
                if values.is_empty() { "–".to_string() } else { summary(&mut values) }
            })
            .collect();
        println!("| {name} | {} | {} |", runs.len(), cells.join(" | "));
    }
}
