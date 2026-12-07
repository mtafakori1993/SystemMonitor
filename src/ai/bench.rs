//! Benchmark results for the model comparison, stored in the user-editable
//! `ai-benchmarks.json`.
//!
//! This program does **not** bundle benchmark scores: published numbers differ between
//! harness versions and evaluation conditions, and stale hardcoded scores would be
//! misleading. Instead the file format records, for every entry, the model version,
//! benchmark name, score, source (URL or leaderboard), evaluation date and conditions.
//! Entries can be added via the GUI (Comparison tab → Add benchmark result) or the CLI.
//! Every table that shows benchmark data displays the source and date next to each row,
//! and scores from different benchmarks are never mixed into one number.
use crate::store::{self, Spec};
use serde::{Deserialize, Serialize};

pub const BENCH_SPEC: Spec<Benchmarks> = Spec {
    file: "ai-benchmarks.json",
    version: 1,
    migrate: store::no_migration,
    validate: validate,
};

fn validate(b: &mut Benchmarks) -> Vec<String> {
    let mut notes = vec![];
    let before = b.entries.len();
    b.entries.retain(|e| {
        !e.model.trim().is_empty()
            && !e.benchmark.trim().is_empty()
            && !e.source.trim().is_empty()
            && !e.date.trim().is_empty()
            && e.score.is_finite()
    });
    if b.entries.len() != before {
        notes.push(format!(
            "dropped {} benchmark entries with missing fields",
            before - b.entries.len()
        ));
    }
    notes
}

/// One recorded benchmark result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Model id as shown in catalogs (e.g. "anthropic/claude-sonnet-4.5").
    pub model: String,
    /// Benchmark name (e.g. "SWE-bench Verified", "Terminal-Bench", "LiveCodeBench").
    pub benchmark: String,
    /// Score in the benchmark's own unit (% resolved, pass@1, Elo…).
    pub score: f64,
    /// Where this number comes from (leaderboard URL, paper, vendor report).
    pub source: String,
    /// Evaluation date (YYYY-MM-DD).
    pub date: String,
    /// Model version / snapshot evaluated.
    #[serde(default)]
    pub version: String,
    /// Evaluation conditions (agent scaffold, harness, budget).
    #[serde(default)]
    pub conditions: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Benchmarks {
    pub entries: Vec<Entry>,
}

impl Benchmarks {
    pub fn load() -> Benchmarks {
        let l = store::load(&crate::ai::store::ai_dir(), &BENCH_SPEC);
        for n in &l.notes {
            eprintln!("ai-benchmarks: {n}");
        }
        l.value
    }

    pub fn save(&self) -> Result<(), String> {
        store::save(&crate::ai::store::ai_dir(), &BENCH_SPEC, self)
    }

    /// Entries for one benchmark, best first.
    pub fn ranking(&self, benchmark: &str) -> Vec<&Entry> {
        let mut v: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| e.benchmark.eq_ignore_ascii_case(benchmark))
            .collect();
        v.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        v
    }

    /// Distinct benchmark names present in the file.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.entries.iter().map(|e| e.benchmark.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// Score of `model` on `benchmark`, if recorded.
    pub fn score_of(&self, model: &str, benchmark: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| {
            e.benchmark.eq_ignore_ascii_case(benchmark)
                && (e.model == model || e.model.ends_with(model) || model.ends_with(&e.model))
        })
    }
}

/// Well-known benchmark display names offered when adding an entry (free text allowed).
pub const KNOWN_BENCHMARKS: &[&str] = &[
    "SWE-bench Verified",
    "Terminal-Bench",
    "LiveCodeBench",
    "HumanEval",
    "GPQA Diamond",
    "MMLU-Pro",
    "Aider Polyglot",
];
