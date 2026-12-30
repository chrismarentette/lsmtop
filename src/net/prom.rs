use std::collections::HashMap;

pub fn parse_prom(text: &str) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let key;
        let remaining;
        if let Some(idx) = line.find('{') {
            key = &line[..idx];
            if let Some(r_idx) = line.rfind('}') {
                remaining = &line[r_idx + 1..];
            } else {
                remaining = &line[idx..];
            }
        } else {
            let mut parts = line.split_whitespace();
            key = parts.next().unwrap_or("");
            remaining = if key.is_empty() {
                ""
            } else {
                &line[key.len()..]
            };
        }

        let key = key.trim();
        if key.is_empty() {
            continue;
        }

        let mut parts = remaining.split_whitespace();
        if let Some(val_str) = parts.next() {
            if let Ok(val) = val_str.parse::<f64>() {
                if !val.is_nan() {
                    out.insert(key.to_string(), val);
                }
            }
        }
    }
    normalize_basalt_metrics(&mut out);
    out
}

/// SUM every series of one counter family across its label splits
/// (`fam{a="x"} 5` + `fam{a="y"} 7` ⇒ 12). Last-value parsing alone would
/// keep only the last series — SGLang splits every token counter on
/// `is_streaming`, vLLM on `model_name`/`lora`. Only for CUMULATIVE
/// families: histogram bucket/le lines carry distinct base names
/// (`..._bucket`), so they can never pollute a family sum.
pub fn sum_family(text: &str, family: &str) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut seen = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, remaining) = match line.find('{') {
            Some(idx) => {
                let remaining = match line.rfind('}') {
                    Some(r) => &line[r + 1..],
                    None => &line[idx..],
                };
                (&line[..idx], remaining)
            }
            None => {
                let key = line.split_whitespace().next().unwrap_or("");
                (key, &line[key.len()..])
            }
        };
        if key.trim() != family {
            continue;
        }
        if let Some(val_str) = remaining.split_whitespace().next() {
            if let Ok(val) = val_str.parse::<f64>() {
                if !val.is_nan() {
                    sum += val;
                    seen = true;
                }
            }
        }
    }
    if seen {
        Some(sum)
    } else {
        None
    }
}

/// Map Basalt-Ada Prometheus 0.0.4 series (`basalt_*`) onto the canonical
/// `llamacpp:*` keys consumed by the sampler when `llamacpp:*` series are not
/// already present. Preserves every original `basalt_*` key untouched.
pub fn normalize_basalt_metrics(out: &mut HashMap<String, f64>) {
    const ALIASES: &[(&str, &str)] = &[
        ("basalt_generation_tokens_total", "llamacpp:tokens_predicted_total"),
        ("basalt_decode_seconds_total", "llamacpp:tokens_predicted_seconds_total"),
        ("basalt_prompt_seconds_total", "llamacpp:prompt_seconds_total"),
        ("basalt_requests_running", "llamacpp:requests_processing"),
        ("basalt_requests_waiting", "llamacpp:requests_deferred"),
        ("basalt_draft_tokens_total", "llamacpp:spec_decode_num_draft_tokens_total"),
        ("basalt_draft_tokens_accepted_total", "llamacpp:spec_decode_num_accepted_tokens_total"),
    ];
    for &(src, dst) in ALIASES {
        if !out.contains_key(dst) {
            if let Some(&v) = out.get(src) {
                out.insert(dst.to_string(), v);
            }
        }
    }
    // id:219bb8: `basalt_prompt_tokens_total` counts ALL prompt tokens,
    // prefix-cache hits included (measured live 2026-12-18 on host-a:
    // 169.7M prompt vs 161.8M hits = 95.3% cached). llama.cpp's
    // `prompt_tokens_total` is the UNCACHED COMPUTED count, and the basalt
    // counter also moves in one lump at turn end — aliasing the raw value
    // made the PROMPT curve ride 0 t/s through prefill and spike to
    // 170k+ t/s on completion. Feed the canonical key the difference.
    // Older basalt builds without the hits series keep the raw alias.
    if !out.contains_key("llamacpp:prompt_tokens_total") {
        if let Some(&raw) = out.get("basalt_prompt_tokens_total") {
            let hits = out
                .get("basalt_prefix_cache_hit_tokens_total")
                .copied()
                .unwrap_or(0.0);
            out.insert(
                "llamacpp:prompt_tokens_total".to_string(),
                (raw - hits).max(0.0),
            );
        }
    }
}

/// Parse either Prometheus exposition text (`llamacpp:*` / `basalt_*`) or
/// Basalt-Ada's default JSON `/metrics` payload as a fallback.
pub fn parse_metrics_body(text: &str) -> HashMap<String, f64> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        let mut out = HashMap::new();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(eng) = v.get("engine") {
                if let Some(mc) = eng.get("max_context").and_then(|x| x.as_f64()) {
                    out.insert("basalt_max_context_tokens".to_string(), mc);
                }
            }
            if let Some(live) = v.get("live") {
                if let Some(d) = live.get("tok_s").and_then(|x| x.as_f64()) {
                    out.insert("basalt_decode_tokens_per_second".to_string(), d);
                }
                if let Some(p) = live.get("prefill_tok_s_mean").and_then(|x| x.as_f64()) {
                    out.insert("basalt_prefill_tokens_per_second".to_string(), p);
                }
            }
        }
        return out;
    }
    parse_prom(text)
}

#[cfg(test)]
mod tests {
    use super::{parse_prom, sum_family};

    #[test]
    fn sum_family_adds_label_split_series() {
        let txt = concat!(
            "# TYPE sglang:generation_tokens_total counter\n",
            "sglang:generation_tokens_total{is_streaming=\"false\"} 100\n",
            "sglang:generation_tokens_total{is_streaming=\"true\"} 3.5\n",
            "sglang:generation_tokens 999\n", // base-name neighbour: never included
            "sglang:generation_tokens_total_count 7\n",
            "other 1\n",
        );
        assert_eq!(sum_family(txt, "sglang:generation_tokens_total"), Some(103.5));
        assert_eq!(sum_family(txt, "sglang:nope"), None);
        // NaN series must not poison the sum.
        assert_eq!(sum_family("fam 5\nfam NaN\nfam 2\n", "fam"), Some(7.0));
    }

    #[test]
    fn plain_and_labelled_lines_key_by_base_name() {
        let m = parse_prom(
            "# HELP x\n# TYPE x gauge\nllamacpp:tokens_predicted_total{model=\"m\",instance=\"i\"} 42.5\nbare_metric 7\n",
        );
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&42.5));
        assert_eq!(m.get("bare_metric"), Some(&7.0));
        assert!(!m.contains_key("#")); // comments never enter
    }

    #[test]
    fn junk_is_skipped_never_poisoned() {
        let m = parse_prom("weird{unbalanced 3\nnanish NaN\nnovalue\n\n  \nok_after_junk 1.5\n");
        assert!(!m.contains_key("weird"));
        assert!(!m.contains_key("nanish")); // NaN poisons rates — must not land
        assert_eq!(m.get("ok_after_junk"), Some(&1.5));
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn last_value_wins_like_prometheus_text() {
        let m = parse_prom("dup 1\ndup 2\n");
        assert_eq!(m.get("dup"), Some(&2.0));
    }

    #[test]
    fn basalt_prometheus_series_map_to_canonical_keys() {
        let txt = concat!(
            "# TYPE basalt_generation_tokens_total counter\n",
            "basalt_generation_tokens_total{model_name=\"Qwen4-35B-A3B\"} 1128410\n",
            "basalt_decode_seconds_total{model_name=\"Qwen4-35B-A3B\"} 21008.5\n",
            "basalt_prompt_tokens_total{model_name=\"Qwen4-35B-A3B\"} 88587064\n",
            "basalt_prompt_seconds_total{model_name=\"Qwen4-35B-A3B\"} 4818.9\n",
            "basalt_requests_running{model_name=\"Qwen4-35B-A3B\"} 1\n",
            "basalt_requests_waiting{model_name=\"Qwen4-35B-A3B\"} 0\n",
            "basalt_draft_tokens_total{model_name=\"Qwen4-35B-A3B\"} 153147\n",
            "basalt_draft_tokens_accepted_total{model_name=\"Qwen4-35B-A3B\"} 96651\n",
        );
        let m = parse_prom(txt);
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&1128410.0));
        assert_eq!(m.get("llamacpp:tokens_predicted_seconds_total"), Some(&21008.5));
        // No hits series present (older basalt build): the raw prompt total
        // must pass through unchanged — the subtraction must NOT invent a
        // zero when the cache counter is absent.
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&88587064.0));
        assert_eq!(m.get("llamacpp:prompt_seconds_total"), Some(&4818.9));
        assert_eq!(m.get("llamacpp:requests_processing"), Some(&1.0));
        assert_eq!(m.get("llamacpp:requests_deferred"), Some(&0.0));
        assert_eq!(m.get("llamacpp:spec_decode_num_draft_tokens_total"), Some(&153147.0));
        assert_eq!(m.get("llamacpp:spec_decode_num_accepted_tokens_total"), Some(&96651.0));
        // Native basalt_* keys remain accessible too
        assert_eq!(m.get("basalt_generation_tokens_total"), Some(&1128410.0));
    }

    #[test]
    fn basalt_prompt_maps_to_uncached_computed_tokens() {
        // Live numbers scraped 2026-12-18 on host-a (basalt :8086).
        let txt = concat!(
            "basalt_prompt_tokens_total{model_name=\"Qwen4-35B-A3B\"} 169688229\n",
            "basalt_prefix_cache_hit_tokens_total{model_name=\"Qwen4-35B-A3B\"} 161780121\n",
            "basalt_prompt_seconds_total{model_name=\"Qwen4-35B-A3B\"} 13918.9\n",
        );
        let m = parse_prom(txt);
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&7908108.0));
        assert_eq!(m.get("llamacpp:prompt_seconds_total"), Some(&13918.9));
        // Native series stay untouched — the subtraction never rewrites the
        // engine's own truth, only the canonical alias.
        assert_eq!(m.get("basalt_prompt_tokens_total"), Some(&169688229.0));
        assert_eq!(m.get("basalt_prefix_cache_hit_tokens_total"), Some(&161780121.0));
    }

    #[test]
    fn native_llamacpp_prompt_counter_is_never_rewritten() {
        // NEGATIVE CONTROL: a genuine llama.cpp endpoint that also carries
        // basalt_* series must keep its own uncached prompt counter.
        let txt = concat!(
            "llamacpp:prompt_tokens_total{model_name=\"m\"} 4242\n",
            "basalt_prompt_tokens_total{model_name=\"m\"} 1000000\n",
            "basalt_prefix_cache_hit_tokens_total{model_name=\"m\"} 900000\n",
        );
        let m = parse_prom(txt);
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&4242.0));
    }

    #[test]
    fn cache_hits_above_prompt_clamp_to_zero() {
        // Defensive: scrapes are not transactional — hits must never drive
        // the computed-token count negative (a negative total would read as
        // a counter regression and poison the sampler's restart logic).
        let txt = concat!(
            "basalt_prompt_tokens_total 100\n",
            "basalt_prefix_cache_hit_tokens_total 150\n",
        );
        let m = parse_prom(txt);
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&0.0));
    }

    #[test]
    fn basalt_json_fallback_extracts_live_and_context() {
        let j = r#"{"engine":{"max_context":262144},"live":{"tok_s":54.2,"prefill_tok_s_mean":780.0}}"#;
        let m = super::parse_metrics_body(j);
        assert_eq!(m.get("basalt_max_context_tokens"), Some(&262144.0));
        assert_eq!(m.get("basalt_decode_tokens_per_second"), Some(&54.2));
        assert_eq!(m.get("basalt_prefill_tokens_per_second"), Some(&780.0));

        // Negative assertion: legacy nonexistent keys must not be read.
        let old = r#"{"engine":{"max_context":262144},"live":{"decode_tok_s":54.2,"prefill_tok_s":780.0}}"#;
        let m_old = super::parse_metrics_body(old);
        assert_eq!(m_old.get("basalt_decode_tokens_per_second"), None);
        assert_eq!(m_old.get("basalt_prefill_tokens_per_second"), None);
    }
}
