//! What the measured times mean: which step became slower, and how it is shown.

use std::fmt::Write as _;

/// The steps, in the order a session does them.
pub const STEPS: [&str; 8] = [
    "add documents",
    "add, unknown compressor",
    "add after an edit",
    "checkout",
    "verify",
    "status, all touched",
    "push",
    "clone",
];

/// One step, once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    pub seconds: f64,
    /// The largest process, in MB; only Linux tells.
    pub memory: Option<f64>,
}

/// One program's sessions: for each, every step.
pub type Runs = Vec<[Measured; STEPS.len()]>;

/// A smaller difference than this is noise, however large in percent.
const LEAST_SECONDS: f64 = 0.01;
const LEAST_MEMORY: f64 = 5.0;

/// The old and the new program at one step.
pub struct Line {
    pub step: &'static str,
    pub old: Measured,
    pub new: Measured,
}

fn worse(old: f64, new: f64, least: f64, limit: f64) -> bool {
    new - old > least && new > old * (1.0 + limit / 100.0)
}

impl Line {
    pub fn slower(&self, limit: f64) -> bool {
        worse(self.old.seconds, self.new.seconds, LEAST_SECONDS, limit)
    }

    pub fn larger(&self, limit: f64) -> bool {
        self.old.memory.zip(self.new.memory).is_some_and(|(old, new)| worse(old, new, LEAST_MEMORY, limit))
    }

    fn verdict(&self, limit: f64) -> &'static str {
        match (self.slower(limit), self.larger(limit)) {
            (true, true) => "**slower, more memory**",
            (true, false) => "**slower**",
            (false, true) => "**more memory**",
            (false, false) => "",
        }
    }
}

/// The fastest run of a step counts: other programs only ever make it slower.
fn best(runs: &Runs, step: usize) -> Measured {
    let least = |of: &dyn Fn(&Measured) -> Option<f64>| runs.iter().filter_map(|r| of(&r[step])).reduce(f64::min);
    Measured { seconds: least(&|m| Some(m.seconds)).expect("at least one run"), memory: least(&|m| m.memory) }
}

pub fn compare(old: &Runs, new: &Runs) -> Vec<Line> {
    (0..STEPS.len()).map(|i| Line { step: STEPS[i], old: best(old, i), new: best(new, i) }).collect()
}

pub fn regressed(lines: &[Line], limit: f64) -> bool {
    lines.iter().any(|l| l.slower(limit) || l.larger(limit))
}

fn percent(old: f64, new: f64) -> String {
    format!("{:+.0}%", (new / old - 1.0) * 100.0)
}

/// As Markdown, which CI shows on the run's page.
pub fn table(lines: &[Line], limit: f64) -> String {
    let mut out = String::from("| Step | Old | New | Time | Memory, old | New | |\n|---|--:|--:|--:|--:|--:|---|\n");
    for l in lines {
        let memory = |m: Option<f64>| m.map_or("-".into(), |mb| format!("{mb:.0} MB"));
        let (old, new) = (l.old.seconds, l.new.seconds);
        let row = [
            l.step.to_string(),
            format!("{old:.3} s"),
            format!("{new:.3} s"),
            percent(old, new),
            memory(l.old.memory),
            memory(l.new.memory),
            l.verdict(limit).to_string(),
        ];
        writeln!(out, "| {} |", row.join(" | ")).unwrap();
    }
    out
}

/// One JSON object per step and line. `about` is what all of them share:
/// names and values, none with a character JSON has to escape.
pub fn json(lines: &[Line], about: &[(&str, String)]) -> String {
    let mut out = String::new();
    for l in lines {
        out.push('{');
        for (name, value) in about {
            write!(out, "\"{name}\": \"{value}\", ").unwrap();
        }
        let number = |v: Option<f64>| v.map_or("null".into(), |v| format!("{v:.1}"));
        writeln!(
            out,
            "\"step\": \"{}\", \"old_s\": {:.4}, \"new_s\": {:.4}, \"ratio\": {:.3}, \"old_mb\": {}, \"new_mb\": {}}}",
            l.step,
            l.old.seconds,
            l.new.seconds,
            l.new.seconds / l.old.seconds,
            number(l.old.memory),
            number(l.new.memory),
        )
        .unwrap();
    }
    out
}
