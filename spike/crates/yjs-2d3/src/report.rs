//! The result files of S1-S4 and S6: the machine, the commit, the command, the numbers.
//!
//! Each run of a subcommand (or of one part of it, when a spike is split so that no run passes 10 minutes) writes
//! `results/parts/<spike>-<mac|linux>-<part>.md` and prints the same text (on the Linux machine the printed text is
//! the way back: `buri-run` copies no file back). `yjs-2d3 report <spike>` joins the parts into
//! `results/<spike>.md`, with one table of the verdict lines of all parts: a column per engine. A verdict line of a part
//! is `VERDICT<TAB><row><TAB><engine><TAB><value>`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub fn results_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("results")
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The machine: model, CPU, memory, OS, and the disk of `data_dir` (where the databases of the run are).
pub fn machine(data_dir: &Path) -> Vec<String> {
    let dir = data_dir.to_string_lossy().to_string();
    let mut lines = Vec::new();
    if cfg!(target_os = "macos") {
        let get = |name: &str| run("sysctl", &["-n", name]).unwrap_or_else(|| "unknown".into());
        lines.push(format!("Mac model: {}", get("hw.model")));
        lines.push(format!("CPU: {} ({} cores)", get("machdep.cpu.brand_string"), get("hw.ncpu")));
        let memory = get("hw.memsize").parse::<u64>().map_or_else(|_| "unknown".into(), |b| format!("{} GiB", b >> 30));
        lines.push(format!("Memory: {memory}"));
        lines.push(format!("OS: macOS {}", run("sw_vers", &["-productVersion"]).unwrap_or_else(|| "unknown".into())));
        let device = run("df", &[&dir]).and_then(|t| t.lines().nth(1).and_then(|l| l.split_whitespace().next()).map(str::to_string));
        let pick = |info: &str, key: &str| {
            info.lines()
                .find(|l| l.trim_start().starts_with(key))
                .and_then(|l| l.split_once(':'))
                .map_or("?", |(_, v)| v.trim())
                .to_string()
        };
        let disk = device.as_deref().and_then(|d| run("diskutil", &["info", d])).map_or_else(
            || "unknown".to_string(),
            |info| {
                // An APFS volume names its physical store; the media name is on the whole disk of that store.
                let store = pick(&info, "APFS Physical Store");
                let store = store.trim_start_matches("/dev/").to_string();
                let whole = store
                    .rfind('s')
                    .filter(|&i| i > 4 && !store[i + 1..].is_empty() && store[i + 1..].chars().all(|c| c.is_ascii_digit()))
                    .map_or(store.clone(), |i| store[..i].to_string());
                let media = run("diskutil", &["info", &whole]).map_or_else(|| "?".to_string(), |w| pick(&w, "Device / Media Name"));
                format!(
                    "{media} (store {store}) / solid state: {} / protocol: {} / file system: {}",
                    pick(&info, "Solid State"),
                    pick(&info, "Protocol"),
                    pick(&info, "Type (Bundle)")
                )
            },
        );
        lines.push(format!("Disk of the databases ({}): {disk}", device.unwrap_or_else(|| "?".into())));
    } else {
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|t| {
                t.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split_once(':')).map(|(_, v)| v.trim().to_string())
            })
            .unwrap_or_else(|| "unknown".into());
        lines.push(format!("Host: {}", run("uname", &["-n"]).unwrap_or_else(|| "unknown".into())));
        lines.push(format!("CPU: {cpu} ({} cores)", run("nproc", &[]).unwrap_or_else(|| "?".into())));
        let memory = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|t| t.lines().next().map(|l| l.split_whitespace().nth(1).unwrap_or("?").to_string()))
            .and_then(|kib| kib.parse::<u64>().ok())
            .map_or_else(|| "unknown".into(), |kib| format!("{} GiB", kib >> 20));
        lines.push(format!("Memory: {memory}"));
        lines.push(format!("OS: {}", run("uname", &["-sr"]).unwrap_or_else(|| "unknown".into())));
        let mount = run("findmnt", &["-n", "-o", "SOURCE,FSTYPE,OPTIONS", "-T", &dir]).unwrap_or_else(|| "unknown".into());
        lines.push(format!("File system of the databases: {mount}"));
        lines.push(format!(
            "Disks: {}",
            run("lsblk", &["-d", "-n", "-o", "NAME,ROTA,MODEL,SIZE"]).unwrap_or_else(|| "unknown".into()).replace('\n', "; ")
        ));
    }
    lines.push(format!("Load at the start: {}", run("uptime", &[]).unwrap_or_else(|| "unknown".into())));
    lines
}

/// The commit of the code that runs: `YJS_2D3_COMMIT` when set (a copy with no `.git`), else `git rev-parse HEAD`,
/// with a note when the spike directory has uncommitted changes.
pub fn commit() -> String {
    if let Ok(commit) = std::env::var("YJS_2D3_COMMIT") {
        return commit;
    }
    let dir = env!("CARGO_MANIFEST_DIR");
    let head = run("git", &["-C", dir, "rev-parse", "HEAD"]).unwrap_or_else(|| "unknown (no git)".into());
    // The result files that a run writes are not code: they do not make the commit "uncommitted".
    let dirty = run("git", &["-C", dir, "status", "--porcelain", "--", ".", ":!results"]).is_some_and(|t| !t.is_empty());
    if dirty { format!("{head} + the uncommitted spike changes of this commit") } else { head }
}

pub fn command_line() -> String {
    std::env::args().map(|a| if a.contains(' ') { format!("'{a}'") } else { a }).collect::<Vec<_>>().join(" ")
}

/// The header of a part: the spike, the part, the time, the machine, the commit, the command.
pub fn part_header(spike: &str, part: &str, data_dir: &Path) -> String {
    let mut text = format!("## {spike} part `{part}`\n\n");
    text.push_str(&format!("- Started: {}\n", run("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_default()));
    text.push_str(&format!("- Commit: {}\n", commit()));
    text.push_str(&format!("- Command (the binary and its arguments): `{}`\n", command_line()));
    for line in machine(data_dir) {
        text.push_str(&format!("- {line}\n"));
    }
    text.push('\n');
    text
}

/// The machine kind of the run: the part files and the verdict rows of the Mac and of the Linux machine stay apart.
pub fn machine_kind() -> &'static str {
    if cfg!(target_os = "macos") { "mac" } else { "linux" }
}

pub fn verdict(row: &str, engine: &str, value: &str) -> String {
    format!("VERDICT\t{row} ({})\t{engine}\t{value}\n", machine_kind())
}

static SMOKE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--smoke`: short windows that only prove that the code paths work; no part file is written.
pub fn set_smoke() {
    SMOKE.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn smoke() -> bool {
    SMOKE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `normal`, or `short` in a smoke run.
pub fn window(normal: Duration, short: Duration) -> Duration {
    if smoke() { short } else { normal }
}

/// Writes `results/parts/<spike>-<machine kind>-<part>.md` and prints its text (a smoke run prints only).
pub fn write_part(spike: &str, part: &str, text: &str) -> Result<PathBuf, String> {
    if smoke() {
        println!("{text}\n(smoke run: no part file written; these numbers are not a result)");
        return Ok(PathBuf::new());
    }
    let dir = results_dir().join("parts");
    std::fs::create_dir_all(&dir).map_err(|e| format!("results dir: {}", e.kind()))?;
    let path = dir.join(format!("{spike}-{}-{part}.md", machine_kind()));
    // Other work on the machine changes the latencies: the load at the end goes with the load at the start.
    let text = format!("{text}\n- Load at the end: {}\n", run("uptime", &[]).unwrap_or_else(|| "unknown".into()));
    std::fs::write(&path, &text).map_err(|e| format!("write {}: {}", path.display(), e.kind()))?;
    println!("{text}");
    Ok(path)
}

/// Joins the parts of `spike` into `results/<spike>.md`: `intro`, the verdict table (with the rows that `summarize`
/// makes from the texts of all the parts), then each part.
pub fn assemble(spike: &str, intro: &str, summarize: impl Fn(&[String]) -> Vec<String>) -> Result<PathBuf, String> {
    let dir = results_dir().join("parts");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("read {}: {}", dir.display(), e.kind()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        // `<spike>-<machine kind>-`: the parts of `s3` must not take the parts of `s3-slices`.
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                (n.starts_with(&format!("{spike}-linux-")) || n.starts_with(&format!("{spike}-mac-"))) && n.ends_with(".md")
            })
        })
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(format!("no part of {spike}: no data"));
    }
    let mut rows: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut engines: Vec<String> = Vec::new();
    let mut bodies = String::new();
    let mut texts = Vec::new();
    for name in &names {
        texts.push(std::fs::read_to_string(name).map_err(|e| format!("read {}: {}", name.display(), e.kind()))?);
    }
    // The summary rows are `VERDICT` lines: they go into the table only. The other lines of a part go into the bodies.
    let summary = summarize(&texts);
    let parts = texts.iter().map(|text| (text.as_str(), true));
    for (text, is_part) in parts.chain(summary.iter().map(|row| (row.as_str(), false))) {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VERDICT\t") {
                let mut fields = rest.splitn(3, '\t');
                if let (Some(row), Some(engine), Some(value)) = (fields.next(), fields.next(), fields.next()) {
                    if !engines.iter().any(|e| e == engine) {
                        engines.push(engine.to_string());
                    }
                    rows.entry(row.to_string()).or_default().entry(engine.to_string()).or_default().push(value.to_string());
                }
            } else if is_part {
                bodies.push_str(line);
                bodies.push('\n');
            }
        }
        if is_part {
            bodies.push('\n');
        }
    }
    let mut out =
        format!("{intro}\n\n## Summary (a column per engine)\n\n| | {} |\n|---|{}\n", engines.join(" | "), "---|".repeat(engines.len()));
    for (row, by_engine) in &rows {
        let cells: Vec<String> = engines.iter().map(|e| by_engine.get(e).map_or_else(|| "-".to_string(), |v| v.join("<br>"))).collect();
        out.push_str(&format!("| {row} | {} |\n", cells.join(" | ")));
    }
    out.push_str("\n# Parts (raw output of each run)\n\n");
    out.push_str(&bodies);
    let path = results_dir().join(format!("{spike}.md"));
    std::fs::write(&path, out).map_err(|e| format!("write {}: {}", path.display(), e.kind()))?;
    Ok(path)
}

/// Latencies in microseconds.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub count: usize,
    pub p50: u64,
    pub p99: u64,
    pub p999: u64,
    pub max: u64,
    pub mean: f64,
}

impl Stats {
    pub fn of(values: &[u64]) -> Stats {
        if values.is_empty() {
            return Stats::default();
        }
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let at = |q: f64| {
            let index = ((sorted.len() as f64) * q).ceil() as usize;
            sorted[index.clamp(1, sorted.len()) - 1]
        };
        let sum: u128 = sorted.iter().map(|&v| u128::from(v)).sum();
        Stats {
            count: sorted.len(),
            p50: at(0.50),
            p99: at(0.99),
            p999: at(0.999),
            max: sorted[sorted.len() - 1],
            mean: sum as f64 / sorted.len() as f64,
        }
    }

    /// `count n, p50 x ms, p99 y ms, p99.9 z ms, max m ms, mean w ms`.
    pub fn line(&self) -> String {
        format!(
            "count {}, p50 {}, p99 {}, p99.9 {}, max {}, mean {:.3} ms",
            self.count,
            ms(self.p50),
            ms(self.p99),
            ms(self.p999),
            ms(self.max),
            self.mean / 1000.0
        )
    }
}

/// Microseconds as milliseconds with 3 decimals.
pub fn ms(micros: u64) -> String {
    format!("{:.3} ms", micros as f64 / 1000.0)
}

pub fn ms_of(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.0)
}

pub fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

pub fn mib(bytes: u64) -> String {
    format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// The resident memory of this process now, in KiB (Linux: `/proc/self/status` VmRSS; macOS: `ps -o rss=`).
pub fn rss_kib() -> Option<u64> {
    if cfg!(target_os = "linux") {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
        return line.split_whitespace().nth(1)?.parse().ok();
    }
    run("ps", &["-o", "rss=", "-p", &std::process::id().to_string()])?.trim().parse().ok()
}

pub fn rss_text() -> String {
    rss_kib().map_or_else(|| "unknown".into(), |kib| mib(kib * 1024))
}
