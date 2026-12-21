//! Cross-processor data-cache refusals.
//!
//! Regression for an X-E2S camera run (2026-11-10, first shot after power-on
//! of a two-core development job). Core 1 filled lookup tables in ordinary
//! cached `.bss`. CPU0's statics shared those 32-byte lines, and CPU0 stored
//! to them after core 1's fill: its eviction then wrote CPU0's stale copy of
//! the table bytes back, and whole rows of the job's output took zero table
//! entries. Execution, whose memory is coherent across processors, completed
//! the same job with correct output. Here the shared line is 0x2000..0x2020:
//! core 1 stores the last table byte at 0x2000 and CPU0 stores a static at
//! 0x2008.
use super::tests::{run, set, words};
use super::*;
use crate::rprofile::data_cache;

const TABLE: u32 = 0x2000;
const STATIC: u32 = 0x2008;
const UNCACHED: u32 = 0x4000_0000;
const STRB: u32 = 0xe5c1_2000; // strb r2, [r1]
const LDRB: u32 = 0xe5d1_0000; // ldrb r0, [r1]
const WFI: u32 = 0xe320_f003;
const DCCMVAC: u32 = 0xee07_1f3a; // mcr p15, 0, r1, c7, c10, 1
const DCCISW: u32 = 0xee07_3f5e; // mcr p15, 0, r3, c7, c14, 2

fn system(crn: u32, crm: u32, opc2: u32) -> arm::Coprocessor {
    arm::Coprocessor {
        cp: 15,
        opc1: 0,
        crn,
        crm,
        opc2,
        secure: 0,
        wide: false,
    }
}

/// Two processors sharing 64 KiB of RAM through a write-back alias at 0 and
/// a Normal non-cacheable alias at 0x40000000, as their MPUs declare.
fn cluster() -> (Core, Core, Backing) {
    cluster_with(vec![(0, 0x10000)], None)
}

fn cluster_with(
    checked: Vec<(u64, u64)>,
    timing: Option<data_cache::Timing>,
) -> (Core, Core, Backing) {
    let memory = Memory::default();
    let backing = Backing::aligned_zeros(0x10000, 4096).unwrap();
    let options = Options {
        data_cache: Some(data_cache::Options {
            line_bytes: 32,
            sets: 128,
            ways: 4,
            checked,
            timing,
        }),
        ..Options::default()
    };
    let make = || {
        let cpu = super::tests::processor_with_options(&memory, options.clone());
        unsafe {
            for address in [0, UNCACHED as u64] {
                cpu.map_physical(
                    address,
                    0,
                    0x10000,
                    7,
                    NonNull::new(backing.as_ptr()).unwrap(),
                )
                .unwrap();
            }
        }
        // Region 0: 1 GiB at 0, Normal write-back write-allocate, full
        // access. Region 1: 1 GiB at 0x40000000, Normal non-cacheable.
        for (region, base, access) in [(0, 0, 0x30b), (1, UNCACHED, 0x308)] {
            cpu.coprocessor(system(6, 2, 0), Some(region)).unwrap();
            cpu.coprocessor(system(6, 1, 0), Some(base as u64)).unwrap();
            cpu.coprocessor(system(6, 1, 2), Some((29 << 1) | 1))
                .unwrap();
            cpu.coprocessor(system(6, 1, 4), Some(access)).unwrap();
        }
        let sctlr = cpu.coprocessor(system(1, 0, 0), None).unwrap();
        cpu.coprocessor(system(1, 0, 0), Some(sctlr | 0b101))
            .unwrap();
        set(&cpu, arm::CPSR, 0xd3);
        cpu
    };
    let core0 = make();
    let core1 = make();
    (core0, core1, backing)
}

/// Run `code` at `at` on `cpu` with r1 = `address` until its WFI.
fn execute(cpu: &Core, at: u64, address: u32, code: &[u32]) -> Result<(), String> {
    words(cpu, at, &[code, &[WFI]].concat());
    set(cpu, arm::CORE[1], address);
    set(cpu, arm::CORE[2], 0xff);
    set(cpu, arm::CORE[3], 0);
    match run(cpu, at, 100) {
        Ok(Exit::Hint(Hint::WaitForInterrupt)) => Ok(()),
        Ok(exit) => Err(format!("unexpected exit {exit:?}")),
        Err(error) => Err(format!("{error:?}")),
    }
}

#[test]
fn a_store_into_a_stale_copy_of_another_cores_line_is_refused() {
    // The camera's sequence: CPU0 holds the line, core 1 writes its table
    // half and cleans it to memory, then CPU0 stores into its old copy.
    let (core0, core1, _backing) = cluster();
    execute(&core0, 0x1100, STATIC, &[LDRB]).unwrap();
    execute(&core1, 0x1000, TABLE, &[STRB, DCCMVAC]).unwrap();
    let error = execute(&core0, 0x1200, STATIC, &[STRB]).unwrap_err();
    assert!(error.contains("data-cache coherence hazard"), "{error}");
    assert!(
        error.contains("processor 0 writes 1 byte(s) at 0x2008"),
        "{error}"
    );
    assert!(
        error.contains("hits physical line 0x2000..0x2020"),
        "{error}"
    );
}

#[test]
fn a_store_into_a_line_another_core_holds_dirty_is_refused() {
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    let error = execute(&core0, 0x1100, STATIC, &[STRB]).unwrap_err();
    assert!(
        error.contains("processor 0 writes 1 byte(s) at 0x2008"),
        "{error}"
    );
    assert!(
        error.contains("reaches memory of physical line 0x2000..0x2020"),
        "{error}"
    );
    assert!(error.contains("processor 1's data cache"), "{error}");
    assert!(error.contains("store at pc 0x1000"), "{error}");
}

#[test]
fn a_load_from_a_line_another_core_holds_dirty_is_refused() {
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    let error = execute(&core0, 0x1100, STATIC, &[LDRB]).unwrap_err();
    assert!(
        error.contains("processor 0 reads 1 byte(s) at 0x2008"),
        "{error}"
    );
}

#[test]
fn an_uncached_store_under_a_dirty_line_is_refused() {
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    let error = execute(&core0, 0x1100, UNCACHED | STATIC, &[STRB]).unwrap_err();
    assert!(error.contains("at 0x40002008 (NonCacheable"), "{error}");
}

#[test]
fn tables_written_through_the_uncached_alias_share_lines_safely() {
    // The fix: the tables use the uncached alias, so no cache holds them.
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, UNCACHED | TABLE, &[STRB]).unwrap();
    execute(&core0, 0x1100, STATIC, &[STRB, LDRB]).unwrap();
    execute(&core1, 0x1200, UNCACHED | TABLE, &[LDRB]).unwrap_err();
}

#[test]
fn cleaning_and_invalidating_hand_the_line_over() {
    // Clean+invalidate by set/way (set 0, way 0) drops the line from core 1.
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB, DCCISW]).unwrap();
    execute(&core0, 0x1100, STATIC, &[STRB, DCCMVAC]).unwrap();
    execute(&core1, 0x1200, TABLE, &[LDRB]).unwrap();
    // A clean alone leaves core 1 a copy that CPU0's later store makes stale.
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB, DCCMVAC]).unwrap();
    execute(&core0, 0x1100, STATIC, &[STRB, DCCMVAC]).unwrap();
    let error = execute(&core1, 0x1200, TABLE, &[LDRB]).unwrap_err();
    assert!(
        error.contains("hits physical line 0x2000..0x2020"),
        "{error}"
    );
}

#[test]
fn eviction_writes_a_dirty_line_back() {
    // Four more lines of the same set evict the table line round-robin.
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    for way in 1..4 {
        execute(&core1, 0x1100, TABLE + way * 0x1000, &[LDRB]).unwrap();
    }
    execute(&core0, 0x1200, STATIC, &[LDRB]).unwrap_err();
    execute(&core1, 0x1100, TABLE + 0x4000, &[LDRB]).unwrap();
    execute(&core0, 0x1200, STATIC, &[STRB]).unwrap();
}

const DCIMVAC: u32 = 0xee07_1f36; // mcr p15, 0, r1, c7, c6, 1

/// A bus master such as DMA writes `bytes` bytes of the shared RAM at
/// `physical` and notifies `cpu`, as a board does.
fn bus_write(cpu: &Core, backing: &Backing, physical: u32, bytes: usize) {
    unsafe {
        let pointer = backing.as_ptr().add(physical as usize);
        pointer.write_bytes(0xaa, bytes);
        cpu.backing_written(physical as u64, NonNull::new(pointer).unwrap(), bytes)
            .unwrap();
    }
}

#[test]
fn a_bus_write_under_a_dirty_line_refuses_its_write_back() {
    // Core 1 stores into the table line, then a bus master writes the other
    // half of it before core 1 cleans the line.
    let (_core0, core1, backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    bus_write(&core1, &backing, TABLE + 0x10, 0x10);
    let error = execute(&core1, 0x1100, TABLE, &[DCCMVAC]).unwrap_err();
    assert!(
        error.contains("processor 1 cleans by address 0x2000 (pc 0x1100)"),
        "{error}"
    );
    assert!(
        error.contains("writes back physical line 0x2000..0x2020"),
        "{error}"
    );
    assert!(error.contains("store at pc 0x1000"), "{error}");
    assert!(error.contains("a bus master"), "{error}");
    // Eviction writes the line back too: the fourth line of its set refills
    // the table line's way.
    let (_core0, core1, backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    bus_write(&core1, &backing, TABLE, 4);
    for way in 1..4 {
        execute(&core1, 0x1100, TABLE + way * 0x1000, &[LDRB]).unwrap();
    }
    let error = execute(&core1, 0x1200, TABLE + 0x4000, &[LDRB]).unwrap_err();
    assert!(
        error.contains("processor 1 reads 1 byte(s) at 0x6000"),
        "{error}"
    );
    assert!(
        error.contains("its line fill evicts physical line 0x2000..0x2020"),
        "{error}"
    );
}

#[test]
fn a_bus_write_to_a_clean_or_cleaned_line_runs() {
    // Cleaned before the bus master writes: nothing is written over it, and
    // an invalidate lets the processor read the bus master's bytes.
    let (_core0, core1, backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB, DCCMVAC]).unwrap();
    bus_write(&core1, &backing, TABLE, 4);
    execute(&core1, 0x1100, TABLE, &[DCCMVAC, DCIMVAC, LDRB]).unwrap();
    // A line only read stays clean.
    let (_core0, core1, backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[LDRB]).unwrap();
    bus_write(&core1, &backing, TABLE, 4);
    execute(&core1, 0x1100, TABLE, &[DCCISW]).unwrap();
    // Invalidating a dirty line without cleaning it keeps the bus master's
    // bytes.
    let (_core0, core1, backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    bus_write(&core1, &backing, TABLE, 4);
    execute(&core1, 0x1100, TABLE, &[DCIMVAC, LDRB, STRB, DCCMVAC]).unwrap();
}

#[test]
fn a_bus_write_leaves_a_clean_copy_stale() {
    let (_core0, core1, backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[LDRB]).unwrap();
    bus_write(&core1, &backing, TABLE, 4);
    let error = execute(&core1, 0x1100, TABLE, &[LDRB]).unwrap_err();
    assert!(
        error.contains("hits physical line 0x2000..0x2020"),
        "{error}"
    );
}

#[test]
fn maintenance_through_the_uncached_alias_cleans_nothing() {
    let (core0, core1, _backing) = cluster();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    execute(&core1, 0x1200, UNCACHED | TABLE, &[DCCMVAC]).unwrap();
    assert!(execute(&core0, 0x1100, STATIC, &[STRB]).is_err());
}

#[test]
fn a_disabled_data_cache_holds_no_lines() {
    let (core0, core1, _backing) = cluster();
    let sctlr = core1.coprocessor(system(1, 0, 0), None).unwrap();
    core1
        .coprocessor(system(1, 0, 0), Some(sctlr & !0b100))
        .unwrap();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    execute(&core0, 0x1100, STATIC, &[STRB]).unwrap();
}

#[test]
fn ccsidr_reports_the_geometry_set_way_walks_need() {
    let (core0, _core1, _backing) = cluster();
    execute(&core0, 0x1100, 0, &[0xee30_0f10]).unwrap(); // mrc p15, 1, r0, c0, c0, 0
    assert_eq!(super::tests::get(&core0, arm::CORE[0]), 0xf00f_e019);
}

#[test]
fn snapshots_restore_dirty_lines() {
    let (core0, core1, _backing) = cluster();
    let clean = core1.capture(None).unwrap();
    execute(&core1, 0x1000, TABLE, &[STRB]).unwrap();
    let dirty = core1.capture(None).unwrap();
    let exported = core1.import_captured(&dirty.export().unwrap()).unwrap();
    core1.restore_captured(clean.as_ref()).unwrap();
    execute(&core0, 0x1100, STATIC, &[LDRB, DCCISW]).unwrap();
    for saved in [dirty.as_ref(), exported.as_ref()] {
        core1.restore_captured(saved).unwrap();
        assert!(execute(&core0, 0x1100, STATIC, &[LDRB, DCCISW]).is_err());
    }
}

const LDR_POST_32: u32 = 0xe491_0020; // ldr r0, [r1], #32
const TIMING: data_cache::Timing = data_cache::Timing {
    fill_cycles: 50,
    write_back_cycles: 20,
    preload_fills: 0,
};

/// Sixteen loads of consecutive lines from `address`, then WFI, run in
/// slices of at most `slice` entries; the entries every slice took.
fn sixteen_lines(cpu: &Core, address: u32, slice: usize) -> Vec<u64> {
    words(
        cpu,
        0x1000,
        &[[LDR_POST_32; 16].as_slice(), &[WFI]].concat(),
    );
    set(cpu, arm::CORE[1], address);
    let mut slices = Vec::new();
    let mut exit = run(cpu, 0x1000, slice);
    loop {
        slices.push(cpu.instruction_progress().unwrap());
        match exit {
            Ok(Exit::Hint(Hint::WaitForInterrupt)) => return slices,
            Ok(_) => exit = super::tests::resume(cpu, slice),
            Err(error) => panic!("{error:?}"),
        }
    }
}

#[test]
fn line_fills_cost_their_cycles_in_virtual_time() {
    let (plain, _, _backing) = cluster_with(Vec::new(), None);
    let untimed: u64 = sixteen_lines(&plain, 0x4000, 10_000).iter().sum();
    let (timed, _, _backing) = cluster_with(Vec::new(), Some(TIMING));
    let entries: u64 = sixteen_lines(&timed, 0x4000, 10_000).iter().sum();
    assert_eq!(entries, untimed + 16 * 50);
    let profile = timed.data_cache_profile().unwrap().unwrap();
    assert_eq!(
        (profile.accesses, profile.fills, profile.write_backs),
        (16, 16, 0)
    );
    assert_eq!(profile.stall_entries, 800);
    assert_eq!(profile.granules.len(), 1);
    assert_eq!(profile.granules[0].address, 0x4000);
    // The lines are resident now: the same loads again cost no stall.
    timed.reset_data_cache_profile().unwrap();
    let again: u64 = sixteen_lines(&timed, 0x4000, 10_000).iter().sum();
    assert_eq!(again, untimed);
    assert_eq!(timed.data_cache_profile().unwrap().unwrap().fills, 0);
    // Uncached loads bypass the cache.
    let (timed, _, _backing) = cluster_with(Vec::new(), Some(TIMING));
    let uncached: u64 = sixteen_lines(&timed, UNCACHED | 0x4000, 10_000)
        .iter()
        .sum();
    assert_eq!(uncached, untimed);
}

#[test]
fn a_run_never_passes_its_limit_and_a_wait_follows_the_stall() {
    let (plain, _, _backing) = cluster_with(Vec::new(), None);
    let untimed: u64 = sixteen_lines(&plain, 0x4000, 10_000).iter().sum();
    let (timed, _, _backing) = cluster_with(Vec::new(), Some(TIMING));
    let slices = sixteen_lines(&timed, 0x4000, 30);
    assert!(slices.iter().all(|&entries| entries <= 30), "{slices:?}");
    // The stall the loads owe comes before the wait: later slices charge it,
    // and the wait executes once nothing is owed.
    assert_eq!(slices.iter().sum::<u64>(), untimed + 800, "{slices:?}");
}

#[test]
fn an_untimed_cache_leaves_virtual_time_alone() {
    let (plain, _, _backing) = cluster_with(Vec::new(), None);
    let untimed: u64 = sixteen_lines(&plain, 0x4000, 10_000).iter().sum();
    let (checked, _, _backing) = cluster();
    assert_eq!(
        sixteen_lines(&checked, 0x4000, 10_000).iter().sum::<u64>(),
        untimed
    );
    assert_eq!(checked.data_cache_profile().unwrap(), None);
}

#[test]
fn preload_encodings_decode_to_their_addresses() {
    use super::cache::{Offset, PreloadOperand, Shift, preload};
    let operand = |base, add, offset| Some(PreloadOperand { base, add, offset });
    // pld [r2, #64]; pld [r3, #-4]; pld [r1, r2, lsl #2]
    assert_eq!(
        preload(0xf5d2_f040, false),
        operand(2, true, Offset::Immediate(64))
    );
    assert_eq!(
        preload(0xf553_f004, false),
        operand(3, false, Offset::Immediate(4))
    );
    assert_eq!(
        preload(0xf7d1_f102, false),
        operand(
            1,
            true,
            Offset::Register {
                index: 2,
                shift: Shift::Left(2)
            }
        )
    );
    // pldw [r2, #64] and pli [r2, #64] are not data preloads; nor is a load.
    assert_eq!(preload(0xf592_f040, false), None);
    assert_eq!(preload(0xf4d2_f040, false), None);
    assert_eq!(preload(0xe592_0040, false), None);
    // Thumb: pld [r2, #64]; pld [r2, #-8]; pld [r1, r2, lsl #3]; pld [pc, #-16]
    assert_eq!(
        preload(0xf040_f892, true),
        operand(2, true, Offset::Immediate(64))
    );
    assert_eq!(
        preload(0xfc08_f812, true),
        operand(2, false, Offset::Immediate(8))
    );
    assert_eq!(
        preload(0xf032_f811, true),
        operand(
            1,
            true,
            Offset::Register {
                index: 2,
                shift: Shift::Left(3)
            }
        )
    );
    assert_eq!(
        preload(0xf010_f81f, true),
        operand(15, false, Offset::Immediate(16))
    );
    // ldr.w r0, [r2, #64] is not.
    assert_eq!(preload(0x0040_f8d2, true), None);
}

const PLD_128: u32 = 0xf5d1_f080; // pld [r1, #128]
const MOV_R0_R0: u32 = 0xe1a0_0000;

/// Sixteen line loads from 0x4000, each after a preload four lines ahead and
/// followed by sixty instructions of work; the entries the walk took.
fn preloaded_walk(cpu: &Core, preload: bool) -> u64 {
    let mut program = Vec::new();
    for _ in 0..16 {
        program.push(if preload { PLD_128 } else { MOV_R0_R0 });
        program.push(LDR_POST_32);
        program.extend([MOV_R0_R0; 60]);
    }
    program.push(WFI);
    words(cpu, 0x1000, &program);
    set(cpu, arm::CORE[1], 0x4000);
    let mut entries = 0;
    let mut exit = run(cpu, 0x1000, 10_000);
    loop {
        entries += cpu.instruction_progress().unwrap();
        match exit {
            Ok(Exit::Hint(Hint::WaitForInterrupt)) => return entries,
            Ok(_) => exit = super::tests::resume(cpu, 10_000),
            Err(error) => panic!("{error:?}"),
        }
    }
}

#[test]
fn preloads_hide_fills_behind_the_work_between_them() {
    let preloading = data_cache::Timing {
        preload_fills: 2,
        ..TIMING
    };
    let (plain, _, _backing) = cluster_with(Vec::new(), None);
    let untimed = preloaded_walk(&plain, true);
    let (cpu, _, _backing) = cluster_with(Vec::new(), Some(preloading));
    let hidden = preloaded_walk(&cpu, true) - untimed;
    let profile = cpu.data_cache_profile().unwrap().unwrap();
    // Lines 4..20 were preloaded; the first four missed, each queued behind
    // the preload issued just before it. Every later fill was hidden.
    assert_eq!((profile.fills, profile.preloads), (20, 16));
    assert!(hidden > 3 * 100 && hidden <= 4 * 100, "{hidden}");
    // Without preload instructions each load stalls for its whole fill.
    let (cpu, _, _backing) = cluster_with(Vec::new(), Some(preloading));
    assert_eq!(preloaded_walk(&cpu, false) - untimed, 16 * 50);
    // A processor that ignores PLD charges the same walk in full.
    let (cpu, _, _backing) = cluster_with(Vec::new(), Some(TIMING));
    assert_eq!(preloaded_walk(&cpu, true) - untimed, 16 * 50);
}
