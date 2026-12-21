//! Post-run, host-side observation of physical memory, shared by the XP5 and
//! application runtimes.
//!
//! Every read here is a host inspection: it never changes modeled state,
//! scheduling or execution, and no range is tied to a particular program.

use crate::host::parse_number;
use fujimod_emulator::board::Board;
use std::path::Path;

/// Limit the memory allocated for any one physical dump.
pub const DUMP_LIMIT: u64 = 16 << 20;

/// Parse `ADDR:LEN[;ADDR:LEN...]`; `option` names the flag for error messages.
pub fn parse_ranges(option: &str, spec: &str) -> Result<Vec<(u64, u64)>, String> {
    spec.split(';')
        .filter(|item| !item.trim().is_empty())
        .map(|item| {
            let (address, length) = item
                .split_once(':')
                .ok_or_else(|| format!("{option} item {item:?} is not ADDR:LEN"))?;
            let address = parse_number(address.trim())?;
            let length = parse_number(length.trim())?;
            if length == 0 || address.checked_add(length).is_none() {
                return Err(format!("{option} range {item:?} is empty or overflows"));
            }
            Ok((address, length))
        })
        .collect()
}

/// Parse `--dump` ranges with the allocation bound and no repeated addresses.
pub fn parse_dumps(spec: &str) -> Result<Vec<(u64, usize)>, String> {
    let mut dumps = Vec::new();
    for (address, length) in parse_ranges("--dump", spec)? {
        if length > DUMP_LIMIT {
            return Err(format!("--dump length {length:#x} exceeds {DUMP_LIMIT:#x}"));
        }
        if dumps.iter().any(|(known, _)| *known == address) {
            return Err(format!("--dump address {address:#x} repeats"));
        }
        dumps.push((address, length as usize));
    }
    Ok(dumps)
}

/// Print digests and write `hash.jsonl` into `directory`.
pub fn print_hashes(board: &Board, directory: &Path, ranges: &[(u64, u64)], label: &str) {
    if ranges.is_empty() {
        return;
    }
    let mut lines = String::new();
    for &(address, length) in ranges {
        let line = board.range_digest(address, length).to_string();
        eprintln!("FUJIMOD {label} hash: {line}");
        lines += &(line + "\n");
    }
    if let Err(error) = std::fs::write(directory.join("hash.jsonl"), lines) {
        eprintln!("FUJIMOD {label} hash: {error}");
    }
}

/// Write `dump-<address>.bin` files into `directory`; failures are logged, not returned.
pub fn write_dumps(board: &Board, directory: &Path, dumps: &[(u64, usize)], label: &str) {
    for &(address, length) in dumps {
        let mut bytes = vec![0u8; length];
        let path = directory.join(format!("dump-{address:x}.bin"));
        match board
            .inspect_physical(address, &mut bytes)
            .map_err(|error| error.to_string())
            .and_then(|()| std::fs::write(&path, &bytes).map_err(|error| error.to_string()))
        {
            Ok(()) => eprintln!(
                "FUJIMOD {label} dump: {address:#x}+{length:#x} -> {}",
                path.display()
            ),
            Err(error) => {
                eprintln!("FUJIMOD {label} dump {address:#x}+{length:#x} failed: {error}")
            }
        }
    }
}

/// Report hashes and dumps after a run; both are optional and bounded by the caller.
pub fn report(
    board: &Board,
    directory: &Path,
    dumps: &[(u64, usize)],
    hashes: &[(u64, u64)],
    label: &str,
) {
    print_hashes(board, directory, hashes, label);
    write_dumps(board, directory, dumps, label);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_need_a_positive_bounded_length() {
        assert_eq!(
            parse_ranges("--hash", "0x1000:16; 0x2000:0x10;").unwrap(),
            vec![(0x1000, 16), (0x2000, 16)]
        );
        assert!(parse_ranges("--hash", "").unwrap().is_empty());
        for bad in ["0x1000", "0x1000:0", "x:8", "0xfffffffffffffff0:32"] {
            assert!(parse_ranges("--hash", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn dumps_bound_the_length_and_reject_repeated_addresses() {
        assert_eq!(
            parse_dumps("0x1000:4;0x2000:8").unwrap(),
            vec![(0x1000, 4), (0x2000, 8)]
        );
        assert!(parse_dumps("0x1000:4;0x1000:8").is_err());
        assert!(parse_dumps(&format!("0x1000:{:#x}", DUMP_LIMIT + 1)).is_err());
    }
}
