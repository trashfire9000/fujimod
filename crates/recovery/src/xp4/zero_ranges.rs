//! The FFINIT zero-ranges stage, placed only for a card with runtime-zero ranges.
//!
//! Mods can keep zero-initialized storage in DRAM beyond the RAM image
//! (runtime-zero regions): the card does not carry those zeros, and on
//! X-Processor 4 no mod code runs before the stock boot path. FFINIT
//! therefore zeroes them before it enters RAM. The stage sits in the last
//! 0x100 bytes of FFINIT's zero gap (file 0x3f00, below the template at
//! 0x4000), after the fast SD card read's program when that is installed.
//! FFINIT's RAM entry runs through it: `ffinit_load`'s call of
//! `ffinit_enter_ram` (after the CRC32 check passed), or, with the fast read,
//! the RAM-entry hook's continuation after the bound packed stage. The stage
//! zeroes each range with word stores (MMU and data cache off) and continues
//! at `ffinit_enter_ram`.
//!
//! Without ranges nothing is placed and FFINIT is unchanged byte for byte.
use super::sd_card_fast_read::{self, TOPAZ_SD_HOST};
use super::sd_loader;
use crate::image::{self, Result, put, require, word};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::LazyLock};

const PROGRAM: &[u8] = include_bytes!("../../assets/sd-boot-v1-xp4-zero-ranges.generated.bin");
static LAYOUT: LazyLock<Layout> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../assets/sd-boot-v1-xp4-zero-ranges.generated.json"
    ))
    .expect("checked XP4 FFINIT zero-ranges layout")
});

/// File offset of the stage: the last 0x100 bytes of FFINIT's zero gap.
pub const OFFSET: usize = 0x3f00;
/// FFINIT's template, which follows the zero gap.
const TEMPLATE: usize = 0x4000;
/// Ranges the stage accepts.
pub const MAX_RANGES: usize = 4;
/// Every range starts and ends on this alignment.
pub const ALIGNMENT: u32 = 32;
/// FFINIT's DRAM workspace that a range must not touch: the boot ROM's
/// filesystem objects and the fast read's scratch (workspace + 0x1000,
/// 0x4000 bytes), rounded up to 64 KiB.
pub const WORKSPACE_BYTES: u32 = 0x10000;
/// `ffinit_config` words: payload address, payload size, CRC32, workspace.
const CONFIG_PAYLOAD: usize = 0;
const CONFIG_PAYLOAD_SIZE: usize = 1;
const CONFIG_WORKSPACE: usize = 3;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    schema: u32,
    size: usize,
    max_ranges: usize,
    symbols: BTreeMap<String, usize>,
}

/// Place the stage in `output` (FFINIT placed at `base`) with `ranges`, each
/// `(start, end)`, and route FFINIT's RAM entry through it. Empty `ranges`
/// leave `output` unchanged.
pub fn install(output: &mut [u8], base: u32, ranges: &[(u32, u32)]) -> Result<()> {
    if ranges.is_empty() {
        return Ok(());
    }
    let layout = &*LAYOUT;
    let symbol = |name: &str| -> Result<usize> {
        layout
            .symbols
            .get(name)
            .copied()
            .filter(|value| value + 4 <= layout.size)
            .ok_or_else(|| image::Error::Invalid(format!("Missing zero-ranges symbol {name}")))
    };
    require(
        layout.schema == 1
            && layout.size == PROGRAM.len()
            && layout.max_ranges == MAX_RANGES
            && OFFSET + PROGRAM.len() <= TEMPLATE
            && symbol("zero_ranges_entry")? == 0,
        "Invalid FFINIT zero-ranges layout",
    )?;
    let config = symbol("zero_ranges_config")?;
    let continuation = symbol("zero_ranges_ffinit_enter_ram")?;
    require(
        continuation == config + 4 + 8 * MAX_RANGES,
        "Invalid FFINIT zero-ranges configuration",
    )?;
    let ffinit = &sd_loader::LAYOUT.ffinit.symbols;
    let region = base + TEMPLATE as u32;
    let config_word = |index: usize| word(output, TEMPLATE + ffinit["ffinit_config"] + index * 4);
    let payload = config_word(CONFIG_PAYLOAD)?;
    let payload_end = u64::from(payload) + u64::from(config_word(CONFIG_PAYLOAD_SIZE)?);
    let workspace = config_word(CONFIG_WORKSPACE)?;
    let workspace_end = u64::from(workspace) + u64::from(WORKSPACE_BYTES);
    check_ranges(
        ranges,
        base,
        (u64::from(payload), payload_end),
        (u64::from(workspace), workspace_end),
    )?;
    require(
        output.len() > TEMPLATE
            && image::extent(output, OFFSET, PROGRAM.len())?
                .iter()
                .all(|b| *b == 0),
        "FFINIT's zero-ranges reservation is occupied",
    )?;
    let mut program = PROGRAM.to_vec();
    put(&mut program, config, ranges.len() as u32)?;
    for (index, &(start, end)) in ranges.iter().enumerate() {
        put(&mut program, config + 4 + index * 8, start)?;
        put(&mut program, config + 8 + index * 8, end)?;
    }
    let ffinit_enter_ram = region + ffinit["ffinit_enter_ram"] as u32;
    put(&mut program, continuation, ffinit_enter_ram)?;
    let entry = base + OFFSET as u32;
    let fast = sd_card_fast_read::placement(base)?;
    let fast_config = (fast.config - base) as usize;
    if word(output, fast_config)? == TOPAZ_SD_HOST {
        // The fast read's RAM-entry hook continues at the stage, after any
        // bound packed stage, instead of at `ffinit_enter_ram`.
        let at = (fast.ffinit_enter_ram - base) as usize;
        require(
            word(output, at)? == ffinit_enter_ram && at + 4 <= OFFSET,
            "Fast SD card read does not continue at ffinit_enter_ram",
        )?;
        put(output, at, entry)?;
    } else {
        let start = ffinit["ffinit_load"];
        let end = ffinit
            .values()
            .copied()
            .filter(|&offset| offset > start)
            .min()
            .ok_or_else(|| image::Error::Invalid("ffinit_load has no end".into()))?;
        let site = sd_card_fast_read::branch_site(
            output,
            base,
            &(region + start as u32..region + end as u32),
            ffinit_enter_ram,
            true,
        )?;
        put(
            output,
            site,
            sd_card_fast_read::branch(base + site as u32, entry, true)?,
        )?;
    }
    output[OFFSET..OFFSET + program.len()].copy_from_slice(&program);
    Ok(())
}

/// Ranges must be nonempty, aligned, ordered and disjoint, below FFINIT's
/// SRAM and clear of the loaded payload and FFINIT's workspace.
fn check_ranges(
    ranges: &[(u32, u32)],
    base: u32,
    payload: (u64, u64),
    workspace: (u64, u64),
) -> Result<()> {
    require(
        ranges.len() <= MAX_RANGES,
        &format!("More than {MAX_RANGES} runtime-zero ranges"),
    )?;
    let mut previous = 0u64;
    for &(start, end) in ranges {
        let (low, high) = (u64::from(start), u64::from(end));
        require(
            low < high && start.is_multiple_of(ALIGNMENT) && end.is_multiple_of(ALIGNMENT),
            &format!(
                "Runtime-zero range {start:#x}..{end:#x} is empty or not {ALIGNMENT}-byte aligned"
            ),
        )?;
        require(
            low >= previous,
            "Runtime-zero ranges must be ordered and disjoint",
        )?;
        require(
            high <= u64::from(base),
            "Runtime-zero range reaches FFINIT's SRAM",
        )?;
        for (name, (a, b)) in [
            ("the loaded payload", payload),
            ("FFINIT's workspace", workspace),
        ] {
            require(
                high <= a || b <= low,
                &format!("Runtime-zero range {start:#x}..{end:#x} overlaps {name}"),
            )?;
        }
        previous = high;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u32 = 0xfff10000;

    /// A template-shaped FFINIT: DDR setup code, a zero gap, the template with
    /// `ffinit_load`'s call of `ffinit_enter_ram` and a bound configuration
    /// (payload 0..0x4278000, workspace 0x4280000).
    fn ffinit() -> Vec<u8> {
        let symbols = &sd_loader::LAYOUT.ffinit.symbols;
        let mut output = sd_loader::LAYOUT.ffinit.text.bytes().to_vec();
        output.resize(output.len().max(symbols["ffinit_progress"] + 16), 0);
        let mut file = vec![0x11; 0x1ac0];
        file.resize(TEMPLATE, 0);
        file.extend_from_slice(&output);
        let config = TEMPLATE + symbols["ffinit_config"];
        put(&mut file, config, 0).unwrap();
        put(&mut file, config + 4, 0x4278000).unwrap();
        put(&mut file, config + 12, 0x4280000).unwrap();
        file
    }

    fn ranges() -> Vec<(u32, u32)> {
        vec![(0x1ed00000, 0x1ed45100)]
    }

    #[test]
    fn empty_ranges_leave_ffinit_unchanged() {
        let mut output = ffinit();
        let before = output.clone();
        install(&mut output, BASE, &[]).unwrap();
        assert_eq!(output, before);
    }

    #[test]
    fn stage_is_placed_and_ffinit_load_enters_it() {
        let mut output = ffinit();
        let before = output.clone();
        install(&mut output, BASE, &ranges()).unwrap();
        let symbols = &sd_loader::LAYOUT.ffinit.symbols;
        let config = LAYOUT.symbols["zero_ranges_config"];
        assert_eq!(word(&output, OFFSET + config).unwrap(), 1);
        assert_eq!(word(&output, OFFSET + config + 4).unwrap(), 0x1ed00000);
        assert_eq!(word(&output, OFFSET + config + 8).unwrap(), 0x1ed45100);
        assert_eq!(
            word(
                &output,
                OFFSET + LAYOUT.symbols["zero_ranges_ffinit_enter_ram"]
            )
            .unwrap(),
            BASE + (TEMPLATE + symbols["ffinit_enter_ram"]) as u32
        );
        let changed: Vec<usize> = (0..output.len())
            .step_by(4)
            .filter(|&at| output[at..at + 4] != before[at..at + 4])
            .filter(|&at| !(OFFSET..OFFSET + PROGRAM.len()).contains(&at))
            .collect();
        assert_eq!(
            changed.len(),
            1,
            "only the call of ffinit_enter_ram changes"
        );
        let site = changed[0];
        assert!(
            (TEMPLATE + symbols["ffinit_load"]..TEMPLATE + symbols["ffinit_entry"]).contains(&site)
        );
        assert_eq!(
            word(&output, site).unwrap(),
            sd_card_fast_read::branch(BASE + site as u32, BASE + OFFSET as u32, true).unwrap()
        );
        assert_eq!(output.len(), before.len());
    }

    #[test]
    fn invalid_ranges_are_refused() {
        for (bad, message) in [
            (vec![(0x1ed00010, 0x1ed00100)], "aligned"),
            (vec![(0x1ed00000, 0x1ed00000)], "empty"),
            (vec![(0x4200000, 0x4300000)], "payload"),
            (vec![(0x4280000, 0x4281000)], "workspace"),
            (
                vec![(0x1ed00000, 0x1ed01000), (0x1ed00000, 0x1ed02000)],
                "disjoint",
            ),
            (vec![(0xfff00000, 0xfff20000)], "SRAM"),
            (
                (0..5)
                    .map(|i| (0x1ed00000 + i * 0x1000, 0x1ed00800 + i * 0x1000))
                    .collect(),
                "More than",
            ),
        ] {
            let mut output = ffinit();
            let error = install(&mut output, BASE, &bad).unwrap_err().to_string();
            assert!(error.contains(message), "{bad:x?}: {error}");
        }
    }

    #[test]
    fn a_second_stage_is_refused() {
        let mut output = ffinit();
        install(&mut output, BASE, &ranges()).unwrap();
        let error = install(&mut output, BASE, &ranges())
            .unwrap_err()
            .to_string();
        assert!(error.contains("occupied"), "{error}");
    }

    #[test]
    fn fast_read_continues_at_the_stage_after_its_packed_stage() {
        let symbols = &sd_loader::LAYOUT.ffinit.symbols;
        let region = BASE + TEMPLATE as u32;
        let function = |name: &str| {
            let start = symbols[name];
            let end = symbols
                .values()
                .copied()
                .filter(|&o| o > start)
                .min()
                .unwrap();
            region + start as u32..region + end as u32
        };
        let mut output = ffinit();
        let placed = sd_card_fast_read::install(
            &mut output,
            BASE,
            0x1ac0,
            &sd_card_fast_read::Bindings {
                rom_read: 0xfff025e4,
                workspace: 0x4280000,
                crc_table: region + symbols["ffinit_crc_table"] as u32,
                expected_crc32: region + symbols["ffinit_config"] as u32 + 8,
                template_crc32: region + symbols["ffinit_crc32"] as u32,
                ffinit_load: function("ffinit_load"),
                ffinit_dram_ready: function("ffinit_dram_ready"),
                ffinit_enter_ram: region + symbols["ffinit_enter_ram"] as u32,
            },
        )
        .unwrap();
        let before = output.clone();
        install(&mut output, BASE, &ranges()).unwrap();
        let continuation = (placed.ffinit_enter_ram - BASE) as usize;
        assert_eq!(word(&output, continuation).unwrap(), BASE + OFFSET as u32);
        let changed: Vec<usize> = (0..output.len())
            .step_by(4)
            .filter(|&at| output[at..at + 4] != before[at..at + 4])
            .filter(|&at| !(OFFSET..OFFSET + PROGRAM.len()).contains(&at))
            .collect();
        assert_eq!(
            changed,
            [continuation],
            "only the fast read's continuation word changes"
        );
        assert_eq!(
            word(
                &output,
                OFFSET + LAYOUT.symbols["zero_ranges_ffinit_enter_ram"]
            )
            .unwrap(),
            region + symbols["ffinit_enter_ram"] as u32
        );
    }
}
