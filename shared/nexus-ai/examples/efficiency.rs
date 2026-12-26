//! Host quality gate and timing. Fixed original micro-corpus, not a standard
//! benchmark or a measure of Japanese assistant competence. No power estimate.
use nexus_ai_core::model::{Event, Llama, ModelProvider, ModelSession, Tokenizer};
use std::{fs, path::Path, time::Instant};
fn log_probs(x: &[f32]) -> Vec<f64> {
    let max = x.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
    let z = x.iter().map(|&v| (v as f64 - max).exp()).sum::<f64>().ln() + max;
    x.iter().map(|&v| v as f64 - z).collect()
}
fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let weights = fs::read(root.join("build/models/stories260K.bin")).unwrap();
    let packed = fs::read(root.join("build/models/stories260K.nq8")).unwrap();
    let f = Llama::load(&weights).unwrap();
    let q = Llama::load(&packed).unwrap();
    let t = Tokenizer::load(
        &fs::read(root.join("build/models/tok512.bin")).unwrap(),
        512,
    )
    .unwrap();
    let corpus = fs::read_to_string(root.join("tools/nexus-model/evaluation.txt")).unwrap();
    let (mut n, mut agree, mut kl, mut nf, mut nq) = (0, 0, 0., 0., 0.);
    for text in corpus.lines().filter(|s| !s.is_empty()) {
        let tokens = t.encode(text).unwrap();
        assert!(tokens.len() <= 512);
        let mut a = f.new_state_for(tokens.len()).unwrap();
        let mut b = q.new_state_for(tokens.len()).unwrap();
        for pair in tokens.windows(2) {
            let left = f.next(&mut a, pair[0]).unwrap();
            let right = q.next(&mut b, pair[0]).unwrap();
            agree += usize::from(left == right);
            n += 1;
            let p = log_probs(a.logits().unwrap());
            let r = log_probs(b.logits().unwrap());
            kl += p
                .iter()
                .zip(&r)
                .map(|(&x, &y)| x.exp() * (x - y))
                .sum::<f64>();
            nf -= p[pair[1] as usize];
            nq -= r[pair[1] as usize];
        }
    }
    let (mean_kl, delta_nll, agreement) =
        (kl / n as f64, (nq - nf) / n as f64, agree as f64 / n as f64);
    println!("{{\"quality_tokens\":{n},\"top1_agreement\":{agreement:.8},\"mean_kl\":{mean_kl:.8},\"nll_delta\":{delta_nll:.8},\"f32_perplexity\":{:.6},\"q8_perplexity\":{:.6}}}",(nf/n as f64).exp(),(nq/n as f64).exp());
    // Fixed in advance: close distributions and <= 2% PPL increase on this corpus.
    assert!(
        mean_kl <= 0.002 && delta_nll <= 0.02 && agreement >= 0.97,
        "quantization quality gate failed"
    );
    for (name, model) in [("f32", &f), ("q8", &q)] {
        let mut times = Vec::new();
        let mut generated = 0;
        for _ in 0..7 {
            let prompt = t.encode("Once upon a time").unwrap();
            let start = Instant::now();
            for _ in 0..50 {
                let mut s = ModelSession::new(model, prompt.clone(), 32).unwrap();
                let mut count = 0;
                loop {
                    match s.poll().unwrap() {
                        Event::Prefill => {}
                        Event::Token(_) => count += 1,
                        Event::Finished(_) => break,
                    }
                }
                assert_eq!(count, 32);
                generated = count;
            }
            times.push(start.elapsed().as_secs_f64() * 1000. / 50.);
        }
        times.sort_by(f64::total_cmp);
        println!("{{\"backend\":\"{name}\",\"host_median_ms\":{:.6},\"generated\":{generated},\"resident_weight_bytes\":{},\"kv_bytes_37\":{},\"kv_bytes_512\":{}}}",times[3],model.weight_bytes(),model.new_state_for(37).unwrap().kv_bytes(),model.new_state().kv_bytes());
    }
}
