//! Token estimate and budget/truncation algorithm (PROTOCOL.md §5.1).

use crate::receipt::canonical_json;
use serde_json::Value;

pub const ESTIMATE_METHOD: &str = "canonical compact JSON UTF-8 bytes // 4";

/// `estimate(payload) = len(canonical_json(payload)) // 4`.
pub fn estimate(value: &Value) -> u64 {
    (canonical_json(value).len() / 4) as u64
}

#[derive(Clone, Debug)]
enum PathSeg {
    Key(String),
    Index(usize),
}

fn get_at<'a>(root: &'a Value, path: &[PathSeg]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path {
        match seg {
            PathSeg::Key(k) => {
                cur = cur.as_object()?.get(k)?;
            }
            PathSeg::Index(i) => {
                cur = cur.as_array()?.get(*i)?;
            }
        }
    }
    Some(cur)
}

fn get_at_mut<'a>(root: &'a mut Value, path: &[PathSeg]) -> Option<&'a mut Value> {
    let mut cur = root;
    for seg in path {
        match seg {
            PathSeg::Key(k) => {
                cur = cur.as_object_mut()?.get_mut(k)?;
            }
            PathSeg::Index(i) => {
                cur = cur.as_array_mut()?.get_mut(*i)?;
            }
        }
    }
    Some(cur)
}

/// Depth-first pre-order search for the longest list. Object keys are visited
/// in lexicographic order. Strict `>` keeps the first encountered on ties.
fn find_longest_list(root: &Value) -> Option<(Vec<PathSeg>, usize)> {
    fn visit(
        v: &Value,
        path: &mut Vec<PathSeg>,
        best: &mut Option<(Vec<PathSeg>, usize)>,
    ) {
        match v {
            Value::Array(items) => {
                let len = items.len();
                if best.as_ref().map_or(true, |(_, bl)| len > *bl) {
                    *best = Some((path.clone(), len));
                }
                for (i, item) in items.iter().enumerate() {
                    path.push(PathSeg::Index(i));
                    visit(item, path, best);
                    path.pop();
                }
            }
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for k in keys {
                    path.push(PathSeg::Key(k.clone()));
                    visit(&map[k], path, best);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut best = None;
    let mut path = Vec::new();
    visit(root, &mut path, &mut best);
    best
}

/// Depth-first pre-order search for the longest string (by Unicode code point
/// count), excluding strings stored under key `truncation_note` in any object.
fn find_longest_string(root: &Value) -> Option<(Vec<PathSeg>, usize)> {
    fn visit(
        v: &Value,
        path: &mut Vec<PathSeg>,
        best: &mut Option<(Vec<PathSeg>, usize)>,
    ) {
        match v {
            Value::String(s) => {
                let len = s.chars().count();
                if best.as_ref().map_or(true, |(_, bl)| len > *bl) {
                    *best = Some((path.clone(), len));
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    path.push(PathSeg::Index(i));
                    visit(item, path, best);
                    path.pop();
                }
            }
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for k in keys {
                    if k == "truncation_note" {
                        continue;
                    }
                    path.push(PathSeg::Key(k.clone()));
                    visit(&map[k], path, best);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut best = None;
    let mut path = Vec::new();
    visit(root, &mut path, &mut best);
    best
}

/// Shrink payload in place until estimate <= budget or no more shrinking is
/// possible. Returns true iff any change was made.
pub fn shrink(payload: &mut Value, budget: u64) -> bool {
    let mut truncated = false;
    for _ in 0..100_000 {
        if estimate(payload) <= budget {
            break;
        }
        if let Some((path, len)) = find_longest_list(payload) {
            if len > 1 {
                if let Some(Value::Array(arr)) = get_at_mut(payload, &path) {
                    arr.pop();
                    truncated = true;
                    continue;
                }
            }
        }
        if let Some((path, len)) = find_longest_string(payload) {
            if len > 80 {
                if let Some(Value::String(s)) = get_at_mut(payload, &path) {
                    let new_len = len / 2;
                    let shortened: String = s.chars().take(new_len).collect();
                    *s = shortened;
                    truncated = true;
                    continue;
                }
            }
        }
        break;
    }
    truncated
}

pub fn truncation_note(budget: u64) -> String {
    format!(
        "payload exceeded budget={} tokens (canonical compact JSON UTF-8 bytes // 4 \u{2014} heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest.",
        budget
    )
}

/// Apply the exact enforce_budget algorithm of PROTOCOL.md §5.1.
/// Returns the `truncated` flag; payload is mutated in place (including adding
/// `truncated`/`truncation_note` keys when truncation happened).
pub fn enforce_budget(payload: &mut Value, budget: u64) -> bool {
    let truncated = shrink(payload, budget);
    if truncated {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("truncated".to_string(), Value::Bool(true));
            obj.insert(
                "truncation_note".to_string(),
                Value::String(truncation_note(budget)),
            );
        }
        let _ = shrink(payload, budget);
    }
    truncated
}

/// Helper mainly for tests/traversal verification.
pub fn longest_list_at(root: &Value) -> Option<usize> {
    find_longest_list(root).map(|(p, l)| {
        let _ = get_at(root, &p);
        l
    })
}
