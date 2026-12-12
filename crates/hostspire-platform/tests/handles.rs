//! Opens, reads and closes every system source many times: a source that leaks a handle shows
//! as growth. It is the only test of this file because handles are counted for the whole process.

use hostspire_platform::{Sampler, SamplerConfig, collect_inventory, open_handle_count};

const ROUNDS: usize = 12;
/// Growth allowed for caches and lazily created system state; a leak of one handle per round
/// would add `ROUNDS`.
const ALLOWED_GROWTH: usize = 4;

fn one_round() {
    let mut sampler = Sampler::new(SamplerConfig::default());
    let first = sampler.tick();
    std::thread::sleep(std::time::Duration::from_millis(250));
    let second = sampler.tick();
    assert!(!second.sources.is_empty() && !first.sources.is_empty());
}

#[test]
#[cfg_attr(miri, ignore)]
fn sources_release_what_they_open() {
    let Some(_) = open_handle_count() else {
        return;
    };
    one_round();
    let _ = collect_inventory();
    let before = open_handle_count().unwrap_or(0);
    for _ in 0..ROUNDS {
        one_round();
    }
    let sources = open_handle_count().unwrap_or(0);
    for _ in 0..3 {
        let _ = collect_inventory();
    }
    let after = open_handle_count().unwrap_or(0);
    assert!(
        sources <= before + ALLOWED_GROWTH,
        "sampling grew from {before} to {sources} handles"
    );
    assert!(
        after <= sources + ALLOWED_GROWTH,
        "inventory grew from {sources} to {after} handles"
    );
}
