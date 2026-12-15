//! Deterministic, zero-dependency property-based contract tests for Phase 2 core.
//!
//! Exercises canonical JSON serialization (`json.rs`), response byte/token
//! estimation and budget shrinking (`responses.rs`), and `CommandReceipt`
//! sealing + hash-chain tamper rejection (`receipts.rs`) over arbitrary
//! generated inputs.
//!
//! Controls (all optional):
//! - `GKH_FUZZ_SEED`: u64 seed (decimal or `0x`-prefixed hex). Default: `0x474b485f46555a5a`.
//! - `GKH_FUZZ_CASES`: number of generated cases per property. Default: `256`.

use gkh_core_rs::json::{canonical, default_json, pretty_json};
use gkh_core_rs::receipts::CommandReceipt;
use gkh_core_rs::responses::{enforce_budget, estimate, truncation_note};
use serde_json::{Map, Number, Value};
use std::env;

const DEFAULT_SEED: u64 = 0x474b_485f_4655_5a5a; // "GKH_FUZZ"
const DEFAULT_CASES: usize = 256;

/// Deterministic SplitMix64 PRNG (zero external dependencies).
#[derive(Clone, Debug)]
struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.next_usize(i + 1);
            slice.swap(i, j);
        }
    }
}

fn fuzz_seed() -> u64 {
    match env::var("GKH_FUZZ_SEED") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if let Some(hex_str) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex_str, 16).unwrap_or(DEFAULT_SEED)
            } else {
                trimmed.parse::<u64>().unwrap_or(DEFAULT_SEED)
            }
        }
        Err(_) => DEFAULT_SEED,
    }
}

fn fuzz_cases() -> usize {
    env::var("GKH_FUZZ_CASES")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_CASES)
}

/// Generate a string rich in JSON-escaping edge cases: control chars, quotes,
/// backslashes, BMP non-ASCII, line separators, and astral-plane code points.
fn gen_string(rng: &mut Rng, max_chars: usize) -> String {
    const SPECIALS: &[char] = &[
        '"',
        '\\',
        '/',
        '\u{0000}',
        '\u{0008}',
        '\u{000c}',
        '\n',
        '\r',
        '\t',
        '\u{001f}',
        '\u{007f}',
        'é',
        '—',
        '中',
        '\u{2028}',
        '\u{2029}',
        '🚀',
        '𝄞',
        '\u{10ffff}',
    ];
    let len = rng.next_usize(max_chars + 1);
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        match rng.next_usize(10) {
            0..=4 => {
                // Printable ASCII
                let b = 0x20u8 + (rng.next_usize(95) as u8);
                out.push(b as char);
            }
            5..=7 => {
                // Edge-case specials
                let idx = rng.next_usize(SPECIALS.len());
                out.push(SPECIALS[idx]);
            }
            8 => {
                // Arbitrary BMP scalar
                let raw = rng.next_usize(0xd800) as u32;
                if let Some(c) = char::from_u32(raw) {
                    out.push(c);
                }
            }
            _ => {
                // Arbitrary astral scalar (exercises UTF-16 surrogate pairs)
                let raw = 0x1_0000u32 + (rng.next_usize(0x10_0000) as u32);
                if let Some(c) = char::from_u32(raw) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn gen_number(rng: &mut Rng) -> Number {
    match rng.next_usize(8) {
        0 => Number::from(0i64),
        1 => Number::from(-1i64),
        2 => Number::from(i64::MIN),
        3 => Number::from(i64::MAX),
        4 => Number::from(u64::MAX),
        5 => Number::from(rng.next_u64() as i64),
        6 => Number::from(rng.next_u64()),
        _ => {
            // Finite floating-point values with clean JSON round-trip.
            let mantissa = (rng.next_u64() as i64) % 1_000_000;
            let scale = match rng.next_usize(5) {
                0 => 10.0,
                1 => 100.0,
                2 => 1000.0,
                3 => 0.5,
                _ => 1e-4,
            };
            let f = (mantissa as f64) / scale;
            Number::from_f64(f).unwrap_or_else(|| Number::from(0))
        }
    }
}

fn gen_json(rng: &mut Rng, depth: usize) -> Value {
    let tag = if depth == 0 {
        rng.next_usize(4)
    } else {
        rng.next_usize(6)
    };
    match tag {
        0 => Value::Null,
        1 => Value::Bool(rng.next_bool()),
        2 => Value::Number(gen_number(rng)),
        3 => Value::String(gen_string(rng, 24)),
        4 => {
            let len = rng.next_usize(6);
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(gen_json(rng, depth - 1));
            }
            Value::Array(items)
        }
        _ => {
            let len = rng.next_usize(6);
            let mut map = Map::new();
            for _ in 0..len {
                let k = gen_string(rng, 12);
                let v = gen_json(rng, depth - 1);
                map.insert(k, v);
            }
            Value::Object(map)
        }
    }
}

fn shuffle_object_keys(rng: &mut Rng, value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| shuffle_object_keys(rng, v)).collect())
        }
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map
                .iter()
                .map(|(k, v)| (k.clone(), shuffle_object_keys(rng, v)))
                .collect();
            rng.shuffle(&mut entries);
            let mut out = Map::new();
            for (k, v) in entries {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn gen_receipt(rng: &mut Rng) -> CommandReceipt {
    let argc = 1 + rng.next_usize(5);
    let mut argv = Vec::with_capacity(argc);
    for _ in 0..argc {
        argv.push(gen_string(rng, 20));
    }
    let mut r = CommandReceipt::new(
        argv,
        gen_string(rng, 32),
        (rng.next_u64() as i64) % 256,
        gen_string(rng, 64),
        gen_string(rng, 64),
        gen_string(rng, 32),
        (rng.next_u64() % 60_000) as i64,
    );
    r.timed_out = rng.next_bool();
    r.stdin = gen_string(rng, 32);
    r
}

#[test]
fn prop_canonical_json_ascii_and_roundtrip_idempotent() {
    let seed = fuzz_seed();
    let cases = fuzz_cases();
    let mut rng = Rng::new(seed ^ 0x1111_1111_1111_1111);

    for case in 0..cases {
        let value = gen_json(&mut rng, 4);
        let canon = canonical(&value);
        let def = default_json(&value);
        let pretty = pretty_json(&value);

        // All three encoders enforce ensure_ascii=True (byte len == char len).
        for (label, encoded) in [
            ("canonical", &canon),
            ("default_json", &def),
            ("pretty_json", &pretty),
        ] {
            assert!(
                encoded.is_ascii(),
                "seed={seed:#x} case={case}: {label} emitted non-ASCII bytes: {encoded:?}"
            );
            assert_eq!(
                encoded.len(),
                encoded.chars().count(),
                "seed={seed:#x} case={case}: {label} byte length != char count"
            );
        }

        // Canonical output must be valid JSON and idempotent under re-serialization.
        let reparsed: Value = serde_json::from_str(&canon).unwrap_or_else(|e| {
            panic!("seed={seed:#x} case={case}: canonical output not valid JSON: {e}; out={canon}")
        });
        let canon2 = canonical(&reparsed);
        assert_eq!(
            canon, canon2,
            "seed={seed:#x} case={case}: canonical serialization not idempotent"
        );
    }
}

#[test]
fn prop_canonical_json_key_order_independent() {
    let seed = fuzz_seed();
    let cases = fuzz_cases();
    let mut rng = Rng::new(seed ^ 0x2222_2222_2222_2222);

    for case in 0..cases {
        let value = gen_json(&mut rng, 4);
        let shuffled = shuffle_object_keys(&mut rng, &value);
        assert_eq!(
            canonical(&value),
            canonical(&shuffled),
            "seed={seed:#x} case={case}: canonical output depended on object key order"
        );
    }
}

#[test]
fn prop_response_estimate_and_budget_invariants() {
    let seed = fuzz_seed();
    let cases = fuzz_cases();
    let mut rng = Rng::new(seed ^ 0x3333_3333_3333_3333);

    for case in 0..cases {
        let mut obj = Map::new();
        let list_len = rng.next_usize(12);
        let mut items = Vec::with_capacity(list_len);
        for _ in 0..list_len {
            items.push(gen_json(&mut rng, 2));
        }
        obj.insert("items".to_string(), Value::Array(items));
        obj.insert("text".to_string(), Value::String(gen_string(&mut rng, 240)));
        obj.insert("meta".to_string(), gen_json(&mut rng, 2));
        let payload = Value::Object(obj);

        // Estimate must match exact floor(len(default_json(payload)) / 4).
        let encoded = default_json(&payload);
        assert_eq!(
            estimate(&payload),
            (encoded.len() / 4) as i64,
            "seed={seed:#x} case={case}: estimate mismatch vs default_json byte length"
        );

        let budget = match rng.next_usize(5) {
            0 => 0,
            1 => 10,
            2 => 50,
            3 => 200,
            _ => 2_000,
        };
        let before_est = estimate(&payload);
        let mut working = payload.clone();
        let truncated = enforce_budget(&mut working, budget);
        let after_est = estimate(&working);

        if !truncated {
            // If nothing was dropped, payload must be untouched and estimate unchanged.
            assert_eq!(
                working, payload,
                "seed={seed:#x} case={case}: untruncated payload was mutated"
            );
            assert_eq!(before_est, after_est);
        } else {
            // Truncation on an object must stamp both markers and never remove them.
            let m = working.as_object().expect("payload remained an object");
            assert_eq!(
                m.get("truncated"),
                Some(&Value::Bool(true)),
                "seed={seed:#x} case={case}: missing truncated=true marker"
            );
            assert_eq!(
                m.get("truncation_note"),
                Some(&Value::String(truncation_note(budget))),
                "seed={seed:#x} case={case}: truncation_note mismatch"
            );
            // Re-running estimate after budget enforcement must still match default_json len / 4.
            assert_eq!(after_est, (default_json(&working).len() / 4) as i64);
        }
    }
}

#[test]
fn prop_receipt_seal_roundtrip_and_tamper_rejection() {
    let seed = fuzz_seed();
    let cases = fuzz_cases();
    let mut rng = Rng::new(seed ^ 0x4444_4444_4444_4444);

    for case in 0..cases {
        let raw = gen_receipt(&mut rng);
        assert!(
            !raw.is_seal_valid(),
            "seed={seed:#x} case={case}: unsealed receipt must not be valid"
        );

        let prev = if rng.next_bool() {
            String::new()
        } else {
            gen_string(&mut rng, 64)
        };
        let sealed = raw.seal(&prev);

        assert_eq!(sealed.sha256.len(), 64);
        assert!(
            sealed
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "seed={seed:#x} case={case}: sha256 not lowercase hex: {}",
            sealed.sha256
        );
        assert_eq!(sealed.prev_sha256, prev);
        assert!(sealed.is_seal_valid());
        assert_eq!(sealed.recompute_hash(&prev), sealed.sha256);

        // Idempotent re-sealing with same prev_sha256.
        assert_eq!(sealed.seal(&prev), sealed);

        // Value serialization round-trip preserves exact receipt and valid seal.
        let roundtripped = CommandReceipt::from_value(&sealed.to_value()).unwrap_or_else(|e| {
            panic!("seed={seed:#x} case={case}: from_value failed: {e}");
        });
        assert_eq!(roundtripped, sealed);
        assert!(roundtripped.is_seal_valid());

        // Single-field tampering on every one of the 11 fields must invalidate the seal.
        let mut mutations: Vec<(&str, CommandReceipt)> = Vec::with_capacity(11);

        let mut t = sealed.clone();
        t.argv.push("tamper".to_string());
        mutations.push(("argv", t));

        let mut t = sealed.clone();
        t.cwd.push('x');
        mutations.push(("cwd", t));

        let mut t = sealed.clone();
        t.returncode = t.returncode.wrapping_add(1);
        mutations.push(("returncode", t));

        let mut t = sealed.clone();
        t.stdout.push('x');
        mutations.push(("stdout", t));

        let mut t = sealed.clone();
        t.stderr.push('x');
        mutations.push(("stderr", t));

        let mut t = sealed.clone();
        t.started_at.push('x');
        mutations.push(("started_at", t));

        let mut t = sealed.clone();
        t.duration_ms = t.duration_ms.wrapping_add(1);
        mutations.push(("duration_ms", t));

        let mut t = sealed.clone();
        t.timed_out = !t.timed_out;
        mutations.push(("timed_out", t));

        let mut t = sealed.clone();
        t.stdin.push('x');
        mutations.push(("stdin", t));

        let mut t = sealed.clone();
        t.prev_sha256.push('x');
        mutations.push(("prev_sha256", t));

        let mut t = sealed.clone();
        let flipped = if t.sha256.starts_with('0') { '1' } else { '0' };
        t.sha256.replace_range(0..1, &flipped.to_string());
        mutations.push(("sha256", t));

        for (field, tampered) in mutations {
            assert!(
                !tampered.is_seal_valid(),
                "seed={seed:#x} case={case}: tampering with field '{field}' was not rejected"
            );
        }
    }
}

#[test]
fn prop_receipt_hash_chain_integrity() {
    let seed = fuzz_seed();
    let cases = (fuzz_cases() / 4).max(16);
    let mut rng = Rng::new(seed ^ 0x5555_5555_5555_5555);

    for case in 0..cases {
        let chain_len = 2 + rng.next_usize(6);
        let mut chain: Vec<CommandReceipt> = Vec::with_capacity(chain_len);
        let mut prev = String::new();
        for _ in 0..chain_len {
            let sealed = gen_receipt(&mut rng).seal(&prev);
            prev = sealed.sha256.clone();
            chain.push(sealed);
        }

        // Verify valid chain linkage.
        let mut expected_prev = "";
        for (i, r) in chain.iter().enumerate() {
            assert_eq!(
                r.prev_sha256, expected_prev,
                "seed={seed:#x} case={case}: link {i} prev_sha256 mismatch"
            );
            assert!(
                r.is_seal_valid(),
                "seed={seed:#x} case={case}: link {i} invalid seal"
            );
            expected_prev = &r.sha256;
        }

        // Tampering and re-sealing an interior link must break the successor's linkage.
        let idx = rng.next_usize(chain_len - 1);
        let mut forged = chain[idx].clone();
        forged.stdout.push_str("_forged");
        let resealed = forged.seal(&chain[idx].prev_sha256);
        assert_ne!(
            resealed.sha256,
            chain[idx + 1].prev_sha256,
            "seed={seed:#x} case={case}: forged link {idx} collided with successor prev_sha256"
        );
    }
}
