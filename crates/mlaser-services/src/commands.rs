//! `CommandRegistry` (rejecting duplicates) and fuzzy `CommandSearch`.

use crate::usermodes::UserMode;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CommandError {
    #[error("duplicate command id: {0}")]
    DuplicateId(String),
    #[error("unknown command id: {0}")]
    NotFound(String),
    #[error("command '{id}' requires {required:?} mode (active: {active:?})")]
    ForbiddenMode {
        id: String,
        required: UserMode,
        active: UserMode,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub id: String,
    pub label: String,
    pub owner: String,
    pub min_mode: UserMode,
    pub workspace: String,
    pub shortcut: String,
    pub checkable: bool,
    pub takes_arg: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandSearchResult {
    pub spec: CommandSpec,
    pub score: f32,
}

#[derive(Debug, Clone, Default)]
pub struct CommandRegistry {
    commands: IndexMap<String, CommandSpec>,
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, spec: CommandSpec) -> Result<(), CommandError> {
        if self.commands.contains_key(&spec.id) {
            return Err(CommandError::DuplicateId(spec.id));
        }
        self.commands.insert(spec.id.clone(), spec);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&CommandSpec> {
        self.commands.get(id)
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &CommandSpec> {
        self.commands.values()
    }

    pub fn check_allowed(&self, id: &str, mode: UserMode) -> Result<&CommandSpec, CommandError> {
        let spec = self
            .commands
            .get(id)
            .ok_or_else(|| CommandError::NotFound(id.to_string()))?;
        if !mode.allows(spec.min_mode) {
            return Err(CommandError::ForbiddenMode {
                id: id.to_string(),
                required: spec.min_mode,
                active: mode,
            });
        }
        Ok(spec)
    }
}

fn is_boundary(chars: &[char], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = chars[i - 1];
    let cur = chars[i];
    !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase())
}

fn fuzzy_score(query: &str, text: &str) -> f32 {
    let q: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if q.is_empty() {
        return 1.0;
    }
    let orig: Vec<char> = text.chars().collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let n = q.len();
    let m = t.len();
    if n > m {
        return 0.0;
    }
    let same_len = orig.len() == m;
    let bonus: Vec<f32> = (0..m)
        .map(|j| {
            let b = if same_len {
                is_boundary(&orig, j)
            } else {
                is_boundary(&t, j)
            };
            1.0 + if b { 2.0 } else { 0.0 }
        })
        .collect();

    let neg = f32::NEG_INFINITY;
    let mut prev: Vec<f32> = (0..m)
        .map(|j| if t[j] == q[0] { bonus[j] } else { neg })
        .collect();

    for &qc in &q[1..] {
        let mut cur = vec![neg; m];
        let mut run_best = neg;
        for j in 0..m {
            if j >= 2 && prev[j - 2] != neg {
                let v = prev[j - 2] + 0.05 * ((j - 1) as f32);
                if v > run_best {
                    run_best = v;
                }
            }
            if t[j] != qc {
                continue;
            }
            let mut best = neg;
            if j >= 1 && prev[j - 1] != neg {
                best = prev[j - 1] + 1.5;
            }
            if run_best != neg {
                let v = run_best - 0.05 * (j as f32);
                if v > best {
                    best = v;
                }
            }
            if best != neg {
                cur[j] = best + bonus[j];
            }
        }
        prev = cur;
    }

    let mut best = neg;
    for v in prev {
        if v > best {
            best = v;
        }
    }
    if best == neg {
        return 0.0;
    }
    let q_str: String = q.iter().collect();
    let t_str: String = t.iter().collect();
    if t_str.starts_with(&q_str) {
        best += 3.0;
    } else if t_str.contains(&q_str) {
        best += 1.5;
    }
    best -= 0.01 * (m as f32);
    best.max(0.01)
}

pub fn search_commands(
    registry: &CommandRegistry,
    query: &str,
    mode: UserMode,
    limit: usize,
) -> Vec<CommandSearchResult> {
    let q = query.trim();
    let mut results = Vec::new();
    for spec in registry.iter() {
        if !mode.allows(spec.min_mode) {
            continue;
        }
        let score = if q.is_empty() {
            1.0
        } else {
            let s_label = fuzzy_score(q, &spec.label);
            let s_id = fuzzy_score(q, &spec.id) * 0.9;
            let s_ws = fuzzy_score(q, &spec.workspace) * 0.5;
            s_label.max(s_id).max(s_ws)
        };
        if score > 0.0 {
            results.push(CommandSearchResult {
                spec: spec.clone(),
                score,
            });
        }
    }

    if q.is_empty() {
        results.sort_by(|a, b| {
            a.spec
                .label
                .to_lowercase()
                .cmp(&b.spec.label.to_lowercase())
        });
    } else {
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    a.spec
                        .label
                        .to_lowercase()
                        .cmp(&b.spec.label.to_lowercase())
                })
        });
    }

    if limit > 0 && results.len() > limit {
        results.truncate(limit);
    }
    results
}
