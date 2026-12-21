use super::*;

const ENABLED: u32 = 0b101;

#[test]
fn region_attributes_select_the_l1_policy() {
    let region = |attributes| {
        [Region {
            base: 0,
            size: (29 << 1) | 1,
            attributes,
        }]
    };
    for (access, expected) in [
        (0x30b, Policy::WriteBackAllocate), // TEX 001, C B: write-back write-allocate
        (0x303, Policy::WriteBack),         // TEX 000, C B: write-back
        (0x302, Policy::WriteThrough),      // TEX 000, C
        (0x308, Policy::NonCacheable),      // TEX 001: Normal non-cacheable
        (0x301, Policy::NonCacheable),      // Device
        (0x30f, Policy::NonCacheable),      // Shareable write-back
        (0x321, Policy::WriteBackAllocate), // TEX 1BB, inner write-back write-allocate
    ] {
        assert_eq!(
            policy(ENABLED, &region(access), 0x1234),
            expected,
            "{access:#x}"
        );
    }
    assert_eq!(policy(0b001, &region(0x30b), 0x1234), Policy::NonCacheable);
    assert_eq!(policy(0b100, &region(0x30b), 0x1234), Policy::NonCacheable);
    assert_eq!(
        policy(ENABLED, &region(0x30b), 0x4000_0000),
        Policy::NonCacheable
    );
}

#[test]
fn higher_regions_and_disabled_subregions_split_mapped_spans() {
    // Region 0: 1 GiB write-back. Region 1: 0x1000..0x1800 non-cacheable,
    // a 4 KiB region whose upper four subregions are disabled.
    let regions = [
        Region {
            base: 0,
            size: (29 << 1) | 1,
            attributes: 0x30b,
        },
        Region {
            base: 0x1000,
            size: 0xf000 | (11 << 1) | 1,
            attributes: 0x308,
        },
    ];
    let spans = spans(ENABLED, &regions, &[(0, 0x4000, 0x8000_0000)]);
    let summary: Vec<_> = spans
        .iter()
        .map(|s| (s.begin, s.end, s.physical, s.policy))
        .collect();
    assert_eq!(
        summary,
        [
            (0, 0x1000, 0x8000_0000, Policy::WriteBackAllocate),
            (0x1000, 0x1800, 0x8000_1000, Policy::NonCacheable),
            (0x1800, 0x4000, 0x8000_1800, Policy::WriteBackAllocate),
        ]
    );
}

/// The Cortex-R4 L1D of the EXR II: 16 KiB, 4 ways of 128 sets of 32 bytes.
const GEOMETRY: Geometry = Geometry {
    line_bytes: 32,
    sets: 128,
    ways: 4,
};
const TIMING: Timing = Timing {
    fill_cycles: 50,
    write_back_cycles: 20,
    preload_fills: 0,
};
const CACHE_BYTES: u64 = 16 << 10;

fn timed(checked: Vec<(u64, u64)>) -> Cache {
    let lines = std::sync::Arc::new(Lines::new(GEOMETRY).unwrap());
    Cache::new(0, lines, checked, Some(TIMING)).unwrap()
}

/// Word accesses over `begin..end` in address order.
fn walk(cache: &mut Cache, write: bool, begin: u64, end: u64) {
    for address in (begin..end).step_by(4) {
        let hazard = cache
            .access(write, Policy::WriteBackAllocate, address, 4, || Ok(0))
            .unwrap();
        assert_eq!(hazard, None);
    }
}

fn counts(cache: &Cache) -> (u64, u64, u64) {
    let profile = cache.profile();
    (profile.accesses, profile.fills, profile.write_backs)
}

#[test]
fn a_buffer_the_size_of_the_cache_fills_once() {
    let mut cache = timed(Vec::new());
    walk(&mut cache, false, 0, CACHE_BYTES);
    assert_eq!(counts(&cache), (4096, 512, 0));
    walk(&mut cache, false, 0, CACHE_BYTES);
    assert_eq!(counts(&cache), (8192, 512, 0));
    assert_eq!(cache.pending(), 512 * 50);
}

#[test]
fn a_buffer_twice_the_cache_misses_every_line_every_pass() {
    // Round-robin replacement evicts each line before the walk returns to it.
    let mut cache = timed(Vec::new());
    for _ in 0..3 {
        walk(&mut cache, false, 0, 2 * CACHE_BYTES);
    }
    assert_eq!(counts(&cache), (3 * 8192, 3 * 1024, 0));
}

#[test]
fn five_lines_of_one_set_thrash_four_ways() {
    let mut cache = timed(Vec::new());
    let set_stride = 128 * 32;
    for _ in 0..10 {
        for way in 0..5 {
            cache
                .access(
                    false,
                    Policy::WriteBackAllocate,
                    way * set_stride,
                    4,
                    || Ok(0),
                )
                .unwrap();
        }
    }
    assert_eq!(counts(&cache).1, 50);
    // Four lines of one set stay resident.
    let mut cache = timed(Vec::new());
    for _ in 0..10 {
        for way in 0..4 {
            cache
                .access(
                    false,
                    Policy::WriteBackAllocate,
                    way * set_stride,
                    4,
                    || Ok(0),
                )
                .unwrap();
        }
    }
    assert_eq!(counts(&cache).1, 4);
}

#[test]
fn dirty_victims_are_written_back() {
    // An in-place pass over twice the cache: every line is filled, made dirty
    // and later evicted by the second half, then by the next pass.
    let mut cache = timed(Vec::new());
    walk(&mut cache, true, 0, 2 * CACHE_BYTES);
    assert_eq!(counts(&cache), (8192, 1024, 512));
    walk(&mut cache, false, 0, 2 * CACHE_BYTES);
    assert_eq!(counts(&cache), (16384, 2048, 1024));
    assert_eq!(cache.pending(), 2048 * 50 + 1024 * 20);
    let profile = cache.profile();
    assert_eq!(profile.stall_entries, cache.pending());
    assert_eq!(profile.granule_bytes, 1024);
    assert_eq!(profile.granules.len(), 32);
    assert_eq!(
        profile.granules[0],
        fujimod_emulator_cpu::DataCacheGranule {
            address: 0,
            fills: 64,
            write_backs: 32,
        }
    );
}

#[test]
fn uncached_and_non_allocating_stores_cost_nothing() {
    let mut cache = timed(Vec::new());
    for policy in [
        Policy::NonCacheable,
        Policy::WriteBack,
        Policy::WriteThrough,
    ] {
        cache.access(true, policy, 0x100, 4, || Ok(0)).unwrap();
    }
    assert_eq!(counts(&cache), (2, 0, 0));
    assert_eq!(cache.pending(), 0);
    // A load through write-through memory allocates.
    cache
        .access(false, Policy::WriteThrough, 0x100, 4, || Ok(0))
        .unwrap();
    assert_eq!(counts(&cache), (3, 1, 0));
}

#[test]
fn a_clean_writes_back_and_an_invalidate_discards() {
    let mut cache = timed(Vec::new());
    walk(&mut cache, true, 0, 64);
    cache.maintain_line(0, true, false);
    cache.maintain_line(0, true, false);
    cache.maintain_line(32, false, true);
    assert_eq!(counts(&cache), (16, 2, 1));
    walk(&mut cache, true, 0, 32);
    cache.maintain_line(0, true, true);
    assert_eq!(counts(&cache), (24, 2, 2));
    walk(&mut cache, true, 0, 32);
    cache.invalidate_all();
    assert_eq!(counts(&cache), (32, 3, 2));
}

#[test]
fn execution_takes_owed_entries_up_to_its_limit() {
    let mut cache = timed(Vec::new());
    walk(&mut cache, false, 0, 96);
    assert_eq!(cache.pending(), 150);
    assert_eq!(cache.take_pending(100), 100);
    assert_eq!(cache.take_pending(100), 50);
    assert_eq!(cache.take_pending(100), 0);
    // The profile keeps what was owed; a reset starts it again.
    assert_eq!(cache.profile().stall_entries, 150);
    cache.reset_profile();
    assert_eq!(
        cache.profile(),
        fujimod_emulator_cpu::DataCacheProfile {
            granule_bytes: 1024,
            ..Default::default()
        }
    );
}

#[test]
fn timing_still_refuses_hazards_in_checked_lines_only() {
    let lines = std::sync::Arc::new(Lines::new(GEOMETRY).unwrap());
    let mut core0 = Cache::new(0, lines.clone(), vec![(0, 0x1000)], Some(TIMING)).unwrap();
    let mut core1 = Cache::new(1, lines, vec![(0, 0x1000)], Some(TIMING)).unwrap();
    for (address, refused) in [(0x800, true), (0x2000, false)] {
        core1
            .access(true, Policy::WriteBackAllocate, address, 4, || Ok(0x10))
            .unwrap();
        let hazard = core0
            .access(false, Policy::WriteBackAllocate, address, 4, || Ok(0))
            .unwrap();
        assert_eq!(hazard.is_some(), refused, "{address:#x}");
    }
}

#[test]
fn snapshots_keep_dirty_ways_and_owed_entries() {
    let mut cache = timed(Vec::new());
    walk(&mut cache, true, 0, 32);
    let saved = cache.save();
    let mut restored = timed(Vec::new());
    restored.restore(&saved).unwrap();
    assert_eq!(restored.pending(), 50);
    // The restored dirty line is written back when the set's ways refill.
    for way in 1..=4 {
        restored
            .access(false, Policy::WriteBackAllocate, way * 128 * 32, 4, || {
                Ok(0)
            })
            .unwrap();
    }
    assert_eq!(counts(&restored), (4, 4, 1));
}

const PRELOADING: Timing = Timing {
    fill_cycles: 50,
    write_back_cycles: 0,
    preload_fills: 2,
};

fn preloading() -> Cache {
    let lines = std::sync::Arc::new(Lines::new(GEOMETRY).unwrap());
    Cache::new(0, lines, Vec::new(), Some(PRELOADING)).unwrap()
}

/// A row kernel's walk: at each line, preload `ahead` lines on, then read the
/// line's words with `cycles` entries of work per line. Returns the stall the
/// walk paid, in entries.
fn streamed(cache: &mut Cache, lines: u64, ahead: u64, cycles: u64) -> u64 {
    let mut now = 0;
    for line in 0..lines {
        cache.observe_time(now);
        if ahead != 0 {
            let target = (line + ahead) * 32;
            assert_eq!(
                cache.preload(Policy::WriteBackAllocate, target).unwrap(),
                None
            );
        }
        for word in 0..8 {
            if cache.needs_time() {
                cache.observe_time(now);
            }
            let address = line * 32 + word * 4;
            cache
                .access(false, Policy::WriteBackAllocate, address, 4, || Ok(0))
                .unwrap();
        }
        // The owed stall is time that passed.
        now += cycles + cache.take_pending(u64::MAX);
    }
    now - lines * cycles
}

#[test]
fn preloads_hide_a_stream_the_port_keeps_up_with() {
    // 64 entries of work a line and 50 a fill: four lines ahead hides every
    // fill but the first four. Those miss, each queued behind the preload
    // issued just before it, so each waits for two fills.
    let mut cache = preloading();
    let stall = streamed(&mut cache, 256, 4, 64);
    let profile = cache.profile();
    assert_eq!(profile.fills, 260);
    assert_eq!(profile.preloads, 256);
    assert_eq!(stall, 4 * 100);
    // Without preloads every line stalls for its fill.
    let mut cache = preloading();
    assert_eq!(streamed(&mut cache, 256, 0, 64), 256 * 50);
}

#[test]
fn preloads_cannot_beat_memory_bandwidth() {
    // 10 entries of work a line against 50 a fill: the port, not the
    // preloads, sets the walk's speed, at one line per fill.
    let mut cache = preloading();
    let stall = streamed(&mut cache, 256, 4, 10);
    let floor = 256 * (50 - 10);
    assert!(stall >= floor && stall <= floor + 4 * 50, "{stall}");
}

#[test]
fn preloads_with_every_linefill_busy_wait_for_the_oldest() {
    let mut cache = preloading();
    cache.observe_time(0);
    for line in 0..3 {
        cache.preload(Policy::WriteBackAllocate, line * 32).unwrap();
    }
    // Two in flight complete at 50 and 100; the third waits until 50.
    assert_eq!(cache.pending(), 50);
    assert_eq!(cache.profile().preloads, 3);
}

#[test]
fn a_demand_miss_queues_behind_preloads_and_a_hit_waits_for_its_fill() {
    let mut cache = preloading();
    cache.observe_time(0);
    cache.preload(Policy::WriteBackAllocate, 0).unwrap();
    cache.preload(Policy::WriteBackAllocate, 32).unwrap();
    // At 10 a miss on a third line waits for both preloads, then its own fill.
    cache.observe_time(10);
    cache
        .access(false, Policy::WriteBackAllocate, 64, 4, || Ok(0))
        .unwrap();
    assert_eq!(cache.take_pending(u64::MAX), 150 - 10);
    // The second preloaded line arrived at 100: no wait at 150.
    cache.observe_time(150);
    cache
        .access(false, Policy::WriteBackAllocate, 32, 4, || Ok(0))
        .unwrap();
    assert_eq!(cache.pending(), 0);
    assert_eq!(cache.profile().fills, 3);
}

#[test]
fn preloads_of_held_or_uncached_lines_and_untimed_preloads_do_nothing() {
    let mut cache = preloading();
    cache.observe_time(0);
    cache.preload(Policy::NonCacheable, 0).unwrap();
    walk(&mut cache, false, 0, 32);
    cache.observe_time(100);
    cache.preload(Policy::WriteBackAllocate, 0).unwrap();
    assert_eq!((cache.profile().fills, cache.profile().preloads), (1, 0));
    let mut cache = timed(Vec::new());
    assert!(!cache.preloads());
    cache.preload(Policy::WriteBackAllocate, 0).unwrap();
    assert_eq!(cache.profile().fills, 0);
}

#[test]
fn fills_in_flight_carry_into_the_next_run_and_snapshots() {
    let mut cache = preloading();
    cache.observe_time(1000);
    cache.preload(Policy::WriteBackAllocate, 0).unwrap();
    // The run ends 20 entries later; 30 of the fill are left.
    cache.end_run(1020);
    assert!(cache.needs_time());
    let saved = cache.save();
    let mut restored = preloading();
    restored.restore(&saved).unwrap();
    for cache in [&mut cache, &mut restored] {
        cache.observe_time(0);
        cache
            .access(false, Policy::WriteBackAllocate, 0, 4, || Ok(0))
            .unwrap();
        assert_eq!(cache.pending(), 30);
    }
}

/// One processor's cache that checks `0..0x1000`, without timing.
fn checked() -> (Cache, std::sync::Arc<Lines>) {
    let lines = std::sync::Arc::new(Lines::new(GEOMETRY).unwrap());
    let cache = Cache::new(0, lines.clone(), vec![(0, 0x1000)], None).unwrap();
    (cache, lines)
}

/// A store at 0x100 from pc 0x40 makes line 8 (0x100..0x120) dirty.
fn dirty_line(cache: &mut Cache) {
    let hazard = cache
        .access(true, Policy::WriteBackAllocate, 0x100, 4, || Ok(0x40))
        .unwrap();
    assert_eq!(hazard, None);
}

const OVERWRITTEN: Hazard = Hazard::Overwritten { line: 8, pc: 0x40 };

#[test]
fn a_bus_write_under_a_dirty_line_refuses_its_clean() {
    for invalidate in [false, true] {
        let (mut cache, lines) = checked();
        dirty_line(&mut cache);
        lines.bus_written(0x118, 2);
        assert_eq!(
            cache.maintain_line(0x100, true, invalidate),
            Some(OVERWRITTEN)
        );
        // Set 8, way 0.
        assert_eq!(
            cache.maintain_way(8, 0, true, invalidate),
            Some(OVERWRITTEN)
        );
    }
}

#[test]
fn a_bus_write_under_a_dirty_line_refuses_its_eviction() {
    let (mut cache, lines) = checked();
    dirty_line(&mut cache);
    lines.bus_written(0xf0, 0x20);
    // Three more lines of set 8 fill the other ways; the fourth evicts line 8.
    for way in 1..4 {
        let hazard = cache
            .access(
                false,
                Policy::WriteBackAllocate,
                0x100 + way * 0x1000,
                4,
                || Ok(0),
            )
            .unwrap();
        assert_eq!(hazard, None);
    }
    let hazard = cache
        .access(false, Policy::WriteBackAllocate, 0x4100, 4, || Ok(0))
        .unwrap();
    assert_eq!(hazard, Some(OVERWRITTEN));
}

#[test]
fn invalidating_an_overwritten_dirty_line_keeps_the_bus_masters_bytes() {
    let (mut cache, lines) = checked();
    dirty_line(&mut cache);
    lines.bus_written(0x100, 4);
    assert_eq!(cache.maintain_line(0x100, false, true), None);
    // The line refills from memory and is dirtied anew.
    dirty_line(&mut cache);
    assert_eq!(cache.maintain_line(0x100, true, true), None);
}

#[test]
fn a_bus_write_after_a_clean_or_to_a_clean_line_is_never_written_over() {
    let (mut cache, lines) = checked();
    dirty_line(&mut cache);
    assert_eq!(cache.maintain_line(0x100, true, false), None);
    lines.bus_written(0x100, 4);
    assert_eq!(cache.maintain_line(0x100, true, false), None);
    // The clean copy is now older than memory: a hit is refused until the
    // line is invalidated.
    assert_eq!(
        cache
            .access(false, Policy::WriteBackAllocate, 0x100, 4, || Ok(0))
            .unwrap(),
        Some(Hazard::Stale { line: 8 })
    );
    assert_eq!(cache.maintain_line(0x100, false, true), None);
    dirty_line(&mut cache);
    assert_eq!(cache.maintain_line(0x100, true, true), None);
}

#[test]
fn bus_writes_outside_checked_lines_are_not_followed() {
    let (mut cache, lines) = checked();
    let hazard = cache
        .access(true, Policy::WriteBackAllocate, 0x2100, 4, || Ok(0x40))
        .unwrap();
    assert_eq!(hazard, None);
    lines.bus_written(0x2100, 4);
    lines.bus_written(u64::from(u32::MAX), 0x100);
    assert_eq!(cache.maintain_line(0x2100, true, false), None);
}

#[test]
fn snapshots_keep_a_bus_write_under_a_dirty_line() {
    let (mut cache, lines) = checked();
    dirty_line(&mut cache);
    lines.bus_written(0x100, 4);
    let saved = cache.save();
    let (mut restored, _) = checked();
    restored.restore(&saved).unwrap();
    assert_eq!(
        restored.maintain_line(0x100, true, false),
        Some(OVERWRITTEN)
    );
    // A snapshot taken before the bus write restores a line it may write back.
    let (mut cache, _) = checked();
    dirty_line(&mut cache);
    let saved = cache.save();
    let (mut restored, _) = checked();
    restored.restore(&saved).unwrap();
    assert_eq!(restored.maintain_line(0x100, true, false), None);
}
