//! Private, non-coherent L1 data caches of R-profile processors that share
//! RAM.
//!
//! Each processor's data cache is private and nothing keeps the caches
//! coherent with each other, with another alias of the same memory or with
//! bus masters. Execution keeps one coherent copy of memory, so it cannot
//! show what a stale or late-evicted line does on the processor. This model
//! tracks which lines each cache holds, from every load and store to external
//! RAM, the cache maintenance instructions and its own evictions, and refuses
//! the access that would expose an incoherent line:
//!
//! - a cache hit on a line whose memory another agent changed since the
//!   line was filled (a load returns old bytes; a store makes old bytes
//!   dirty, and their eviction later overwrites the other agent's),
//! - any other access to memory while a cache holds the line dirty: a cache
//!   fill or a load through an uncached alias reads bytes the dirty line will
//!   replace, and a memory write is lost when the dirty line is evicted, and
//! - the write-back of a dirty line (a clean, a clean and invalidate or an
//!   eviction) after a bus master such as DMA, or a host write, changed its
//!   memory: the whole line replaces the bus master's bytes. A bus master's
//!   write also leaves every clean copy of the line older than memory.
//!   Invalidating the dirty line without cleaning it discards it and keeps
//!   the bus master's bytes.
//!
//! Each set replaces its ways round-robin, the Cortex-R4/R5 deterministic
//! replacement policy, so a line written long ago leaves the cache the way it
//! would on the processor. Cacheability comes from the processor's SCTLR and
//! PMSAv7 regions.
//!
//! With [`Timing`] the model also follows every cached load and store to RAM,
//! checked or not, and each line fill and dirty write-back costs the
//! processor instruction entries of virtual time. Execution counts one entry
//! per instruction and nothing for memory, so code whose data misses the cache
//! otherwise looks as fast as code whose data fits it. Only the addresses of
//! accesses decide the cost, never the code that makes them.
//!
//! A timed cache also models the processor's preload (PLD) linefills and the
//! one memory port its fills share. A preload starts a fill without stalling;
//! a later access to the line waits only for what is left of it. Fills leave
//! through the port one at a time, so preloads cannot hide more misses than
//! memory bandwidth allows, and a demand miss queues behind the preloads ahead
//! of it. Time is the processor's virtual time in instruction entries.
use fujimod_emulator_cpu::armv7r::{Region, matching_region};
use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// L1 data-cache geometry, as the processor's CCSIDR reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Geometry {
    pub line_bytes: u32,
    pub sets: u32,
    pub ways: u32,
}
impl Geometry {
    fn validate(self) -> Result<(), String> {
        if !self.line_bytes.is_power_of_two()
            || !(16..=4096).contains(&self.line_bytes)
            || !self.sets.is_power_of_two()
            || self.sets > 1 << 15
            || !self.ways.is_power_of_two()
            || self.ways > 32
        {
            return Err("invalid R-profile data-cache geometry".into());
        }
        Ok(())
    }
    fn shift(self) -> u32 {
        self.line_bytes.trailing_zeros()
    }
    /// CCSIDR for the level-1 data cache: write-through, write-back,
    /// read-allocate and write-allocate supported.
    pub fn ccsidr(self) -> u32 {
        0xf << 28 | (self.sets - 1) << 13 | (self.ways - 1) << 3 | (self.shift() - 4)
    }
}

/// The data-cache model of one processor: its geometry and the physical
/// ranges whose accesses the model follows. Following every access to RAM
/// costs a slow-path callback per load and store, so a run names the memory
/// it checks; an empty list checks nothing. Accesses elsewhere are not seen,
/// so their evictions are not either: a checked line stays resident until
/// checked traffic or maintenance removes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub line_bytes: u32,
    pub sets: u32,
    pub ways: u32,
    /// Physical `[begin, end)` ranges.
    #[serde(default)]
    pub checked: Vec<(u64, u64)>,
    /// Charge fills and write-backs to virtual time. The model then follows
    /// every access to RAM, a slow-path callback per load and store.
    #[serde(default)]
    pub timing: Option<Timing>,
}

/// What line traffic costs a processor, in cycles; execution charges one
/// instruction entry per cycle. A fill stalls the access that missed. A
/// write-back is the dirty victim a fill or a clean sends to memory. Uncached
/// accesses, write-through stores and stores that miss without allocating are
/// not charged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    pub fill_cycles: u32,
    pub write_back_cycles: u32,
    /// Preload linefills the processor keeps in flight at once. A preload
    /// that finds them all busy waits for the oldest. Zero: preloads do
    /// nothing, as when the processor treats PLD as a no-op.
    #[serde(default)]
    pub preload_fills: u32,
}
impl Options {
    pub fn geometry(&self) -> Geometry {
        Geometry {
            line_bytes: self.line_bytes,
            sets: self.sets,
            ways: self.ways,
        }
    }
}

/// How a data access through one address uses the L1 data cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Policy {
    /// Write-back, write-allocate.
    WriteBackAllocate,
    /// Write-back; a store that misses writes memory without allocating.
    WriteBack,
    WriteThrough,
    NonCacheable,
}

/// PMSAv7 data memory attributes for `address`. Regions with a higher number
/// take priority. An address no enabled region covers, a disabled MPU or a
/// disabled data cache is non-cacheable. Shareable Normal memory is not
/// cached by the Cortex-R4/R5 L1 data cache.
pub(crate) fn policy(sctlr: u32, regions: &[Region], address: u32) -> Policy {
    if sctlr & 1 == 0 || sctlr & (1 << 2) == 0 {
        return Policy::NonCacheable;
    }
    matching_region(regions, address)
        .map_or(Policy::NonCacheable, |region| attributes(region.attributes))
}

fn attributes(access: u32) -> Policy {
    let (tex, shareable, cb) = ((access >> 3) & 7, access & 4 != 0, access & 3);
    let inner = match (tex, cb) {
        (0, 2) | (4..=7, 2) => Policy::WriteThrough,
        (0, 3) | (4..=7, 3) => Policy::WriteBack,
        (1, 3) | (4..=7, 1) => Policy::WriteBackAllocate,
        _ => Policy::NonCacheable,
    };
    if shareable {
        Policy::NonCacheable
    } else {
        inner
    }
}

/// One contiguous processor address range with a single policy, and the
/// physical address of its first byte.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub begin: u64,
    pub end: u64,
    pub physical: u64,
    pub policy: Policy,
}

/// Split each mapped range at every region and subregion edge, then give
/// each piece the policy of the region that wins there.
pub(crate) fn spans(sctlr: u32, regions: &[Region], maps: &[(u64, u64, u64)]) -> Vec<Span> {
    let edges: Vec<u64> = regions
        .iter()
        .flat_map(|region| region.boundaries())
        .collect();
    let mut result = Vec::new();
    for &(begin, end, physical) in maps {
        let mut cuts: Vec<u64> = edges
            .iter()
            .copied()
            .filter(|&edge| begin < edge && edge < end)
            .collect();
        cuts.push(end);
        cuts.sort_unstable();
        cuts.dedup();
        let mut cursor = begin;
        for cut in cuts {
            let policy = policy(sctlr, regions, cursor as u32);
            match result.last_mut() {
                Some(Span {
                    end: last_end,
                    physical: last_physical,
                    begin: last_begin,
                    policy: last_policy,
                }) if *last_end == cursor
                    && *last_policy == policy
                    && *last_physical + (cursor - *last_begin) == physical + (cursor - begin) =>
                {
                    *last_end = cut;
                }
                _ => result.push(Span {
                    begin: cursor,
                    end: cut,
                    physical: physical + (cursor - begin),
                    policy,
                }),
            }
            cursor = cut;
        }
    }
    result
}

const CHUNK_LINES: usize = 4096;
const MAX_PROCESSORS: usize = 8;

/// Per physical line: the PC of the store that made it dirty (low word), the
/// dirty holder's index plus one, the caches holding it, the caches whose
/// copy is older than memory or another cache's dirty copy, and whether a
/// bus master wrote its memory after it became dirty.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Line(u64);
const OVERWRITTEN: u64 = 1 << 56;
impl Line {
    fn pc(self) -> u32 {
        self.0 as u32
    }
    fn owner(self) -> Option<usize> {
        match (self.0 >> 32) as u8 {
            0 => None,
            owner => Some(owner as usize - 1),
        }
    }
    fn held(self) -> u8 {
        (self.0 >> 40) as u8
    }
    fn stale(self) -> u8 {
        (self.0 >> 48) as u8
    }
    /// Whether a bus master wrote the memory of this dirty line after the
    /// store that made it dirty.
    fn overwritten(self) -> bool {
        self.0 & OVERWRITTEN != 0
    }
    fn with(owner: Option<usize>, pc: u32, held: u8, stale: u8) -> Self {
        let owner = owner.map_or(0, |core| core as u64 + 1);
        Self(pc as u64 | owner << 32 | (held as u64) << 40 | (stale as u64) << 48)
    }
    /// A new dirty holder, or none; memory has not changed under it yet.
    fn set_owner(self, owner: Option<usize>, pc: u32) -> Self {
        Self::with(owner, pc, self.held(), self.stale())
    }
    fn set_held(self, held: u8, stale: u8) -> Self {
        Self(Self::with(self.owner(), self.pc(), held, stale).0 | self.0 & OVERWRITTEN)
    }
    fn set_overwritten(self) -> Self {
        Self(self.0 | OVERWRITTEN)
    }
}

/// Line state shared by every data cache of one memory space.
pub(crate) struct Lines {
    geometry: Geometry,
    chunks: Box<[OnceLock<Box<[AtomicU64]>>]>,
}
impl Lines {
    pub fn new(geometry: Geometry) -> Result<Self, String> {
        geometry.validate()?;
        let lines = (1u64 << 32) >> geometry.shift();
        Ok(Self {
            geometry,
            chunks: (0..(lines as usize).div_ceil(CHUNK_LINES))
                .map(|_| OnceLock::new())
                .collect(),
        })
    }
    pub fn geometry(&self) -> Geometry {
        self.geometry
    }
    fn get(&self, line: u32) -> Line {
        Line(
            self.chunks[line as usize / CHUNK_LINES]
                .get()
                .map_or(0, |chunk| {
                    chunk[line as usize % CHUNK_LINES].load(Ordering::Relaxed)
                }),
        )
    }
    fn update(&self, line: u32, f: impl Fn(Line) -> Line) {
        let chunk = self.chunks[line as usize / CHUNK_LINES]
            .get_or_init(|| (0..CHUNK_LINES).map(|_| AtomicU64::new(0)).collect());
        let _ = chunk[line as usize % CHUNK_LINES].try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |entry| Some(f(Line(entry)).0),
        );
    }
    /// A bus master (DMA or a host write) wrote `bytes` bytes of physical
    /// memory at `physical`. Every clean copy of a touched line is now older
    /// than memory, and a dirty line's write-back would overwrite the new
    /// bytes. Only lines a cache checks hold state, so writes elsewhere cost
    /// one lookup per chunk of lines.
    pub fn bus_written(&self, physical: u64, bytes: usize) {
        let shift = self.geometry.shift();
        let lines = (1u64 << 32) >> shift;
        if bytes == 0 || physical >> shift >= lines {
            return;
        }
        let first = physical >> shift;
        let last = ((physical + bytes as u64 - 1) >> shift).min(lines - 1);
        let mut line = first;
        while line <= last {
            let index = line as usize / CHUNK_LINES;
            let end = ((index + 1) * CHUNK_LINES) as u64;
            if let Some(chunk) = self.chunks[index].get() {
                for line in line..=last.min(end - 1) {
                    let entry = &chunk[line as usize % CHUNK_LINES];
                    if entry.load(Ordering::Relaxed) == 0 {
                        continue;
                    }
                    let _ = entry.try_update(Ordering::Relaxed, Ordering::Relaxed, |entry| {
                        let l = Line(entry);
                        let dirty = l.owner().map_or(0, |owner| 1u8 << owner);
                        let l = l.set_held(l.held(), l.stale() | (l.held() & !dirty));
                        Some(if dirty != 0 { l.set_overwritten() } else { l }.0)
                    });
                }
            }
            line = end;
        }
    }
}

/// An access the model refuses.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Hazard {
    /// This cache hit a line whose memory changed after the fill.
    Stale { line: u64 },
    /// Memory or a fill met a line another cache, or this one, holds dirty.
    Dirty { line: u64, holder: usize, pc: u32 },
    /// This cache would write back a line it made dirty at `pc` over memory
    /// a bus master wrote since.
    Overwritten { line: u64, pc: u32 },
}

const EMPTY: u32 = u32::MAX;

/// Physical bytes per entry of a timing profile.
pub(crate) const GRANULE_SHIFT: u32 = 10;

/// Line traffic counted since the last profile reset.
#[derive(Default)]
struct Profile {
    accesses: u64,
    fills: u64,
    write_backs: u64,
    preloads: u64,
    stall: u64,
    /// Fills and write-backs by granule.
    granules: BTreeMap<u32, (u64, u64)>,
}

/// One processor's data cache: the line in each way of each set.
pub(crate) struct Cache {
    core: usize,
    checked: Vec<(u64, u64)>,
    lines: std::sync::Arc<Lines>,
    ways: Vec<u32>,
    /// Whether the line in each way is dirty.
    dirty: Vec<bool>,
    next: Vec<u8>,
    timing: Option<Timing>,
    /// Entries of fills and write-backs not yet charged to execution.
    pending: u64,
    /// When the line in each way is usable: a preload may still be filling
    /// it. Times count from the start of the current run.
    ready: Vec<u64>,
    /// When the memory port finishes the fills already sent to it.
    port: u64,
    /// The latest processor time execution reported; no fill is in flight
    /// once it reaches `port`.
    seen: u64,
    /// Completion times of the preloads in flight, oldest first.
    preloading: VecDeque<u64>,
    profile: Profile,
}
impl Cache {
    pub fn new(
        core: usize,
        lines: std::sync::Arc<Lines>,
        checked: Vec<(u64, u64)>,
        timing: Option<Timing>,
    ) -> Result<Self, String> {
        if checked
            .iter()
            .any(|&(begin, end)| begin >= end || end > 1 << 32)
        {
            return Err("invalid checked data-cache range".into());
        }
        if core >= MAX_PROCESSORS {
            return Err("data-cache model supports at most eight processors".into());
        }
        let geometry = lines.geometry();
        Ok(Self {
            core,
            checked,
            lines,
            ways: vec![EMPTY; (geometry.sets * geometry.ways) as usize],
            dirty: vec![false; (geometry.sets * geometry.ways) as usize],
            next: vec![0; geometry.sets as usize],
            timing,
            pending: 0,
            ready: vec![0; (geometry.sets * geometry.ways) as usize],
            port: 0,
            seen: 0,
            preloading: VecDeque::new(),
            profile: Profile::default(),
        })
    }
    pub fn timed(&self) -> bool {
        self.timing.is_some()
    }
    /// Whether preload instructions fill lines.
    pub fn preloads(&self) -> bool {
        self.timing.is_some_and(|t| t.preload_fills != 0)
    }
    /// Whether the model follows accesses to `physical`.
    pub fn follows(&self, physical: u64) -> bool {
        self.timing.is_some() || self.checks(physical)
    }
    /// The part of `begin..end` (physical) whose accesses this model follows.
    pub fn followed_parts(&self, begin: u64, end: u64) -> Vec<(u64, u64)> {
        if self.timing.is_some() {
            return vec![(begin, end)];
        }
        self.checked_parts(begin, end).collect()
    }
    /// Whether any byte of `line` is checked: only checked lines keep the
    /// shared state that coherence hazards need.
    fn shared(&self, line: u32) -> bool {
        let begin = self.line_address(line as u64);
        let end = begin + self.geometry().line_bytes as u64;
        self.checked.iter().any(|&(b, e)| b < end && begin < e)
    }
    /// Entries owed to execution.
    pub fn pending(&self) -> u64 {
        self.pending
    }
    /// Take at most `limit` owed entries for execution to charge.
    pub fn take_pending(&mut self, limit: u64) -> u64 {
        let taken = self.pending.min(limit);
        self.pending -= taken;
        taken
    }
    /// Count a fill or write-back of `line` and charge `stall` entries for it.
    fn charge(&mut self, line: u32, write_back: bool, stall: u64) {
        if self.timing.is_none() {
            return;
        }
        if write_back {
            self.profile.write_backs += 1;
        } else {
            self.profile.fills += 1;
        }
        self.stall(stall);
        let granule = (self.line_address(line as u64) >> GRANULE_SHIFT) as u32;
        let counts = self.profile.granules.entry(granule).or_default();
        if write_back {
            counts.1 += 1;
        } else {
            counts.0 += 1;
        }
    }
    fn stall(&mut self, entries: u64) {
        self.pending += entries;
        self.profile.stall += entries;
    }
    fn write_back_cycles(&self) -> u64 {
        self.timing.map_or(0, |t| u64::from(t.write_back_cycles))
    }
    /// Whether a fill may still be in flight, so the next access needs the
    /// processor's current time from [`Cache::observe_time`].
    pub fn needs_time(&self) -> bool {
        self.port > self.seen
    }
    /// The processor's current virtual time in this run, before the entries
    /// it still owes this cache.
    pub fn observe_time(&mut self, now: u64) {
        self.seen = self.seen.max(now + self.pending);
    }
    /// A run ended after `elapsed` entries: later runs count time from zero,
    /// so fills still in flight keep only what is left of them.
    pub fn end_run(&mut self, elapsed: u64) {
        let left = |time: u64| time.saturating_sub(elapsed);
        self.port = left(self.port);
        for ready in &mut self.ready {
            *ready = left(*ready);
        }
        self.preloading.retain_mut(|time| {
            *time = left(*time);
            *time != 0
        });
        self.seen = 0;
    }
    /// Send a fill to the memory port at `now`; returns when it completes.
    fn send_fill(&mut self, now: u64) -> u64 {
        let fill = self.timing.map_or(0, |t| u64::from(t.fill_cycles));
        self.port = self.port.max(now) + fill;
        self.port
    }
    pub fn profile(&self) -> fujimod_emulator_cpu::DataCacheProfile {
        let p = &self.profile;
        fujimod_emulator_cpu::DataCacheProfile {
            accesses: p.accesses,
            fills: p.fills,
            write_backs: p.write_backs,
            preloads: p.preloads,
            stall_entries: p.stall,
            granule_bytes: 1 << GRANULE_SHIFT,
            granules: p
                .granules
                .iter()
                .map(
                    |(&granule, &(fills, write_backs))| fujimod_emulator_cpu::DataCacheGranule {
                        address: u64::from(granule) << GRANULE_SHIFT,
                        fills,
                        write_backs,
                    },
                )
                .collect(),
        }
    }
    pub fn reset_profile(&mut self) {
        self.profile = Profile::default();
    }
    pub fn geometry(&self) -> Geometry {
        self.lines.geometry()
    }
    /// The part of `begin..end` (physical) this model follows.
    pub fn checked_parts(&self, begin: u64, end: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.checked
            .iter()
            .map(move |&(b, e)| (b.max(begin), e.min(end)))
            .filter(|&(b, e)| b < e)
    }
    pub fn checks(&self, physical: u64) -> bool {
        self.checked
            .iter()
            .any(|&(b, e)| b <= physical && physical < e)
    }
    fn mine(&self) -> u8 {
        1 << self.core
    }
    fn set(&self, line: u32) -> usize {
        line as usize & (self.geometry().sets as usize - 1)
    }
    fn slots(&self, set: usize) -> std::ops::Range<usize> {
        let ways = self.geometry().ways as usize;
        set * ways..(set + 1) * ways
    }
    fn find(&self, line: u32) -> Option<usize> {
        self.slots(self.set(line))
            .find(|&slot| self.ways[slot] == line)
    }
    pub fn line_address(&self, line: u64) -> u64 {
        line << self.geometry().shift()
    }
    /// Physical lines touched by `bytes` bytes starting at `physical`.
    fn lines_of(&self, physical: u64, bytes: usize) -> std::ops::RangeInclusive<u32> {
        let shift = self.geometry().shift();
        (physical >> shift) as u32..=((physical + bytes.max(1) as u64 - 1) >> shift) as u32
    }
    /// Memory changes: every other cache's copy is now older than memory.
    fn memory_written(&self, line: u32) {
        if !self.shared(line) {
            return;
        }
        let mine = self.mine();
        self.lines.update(line, |l| {
            l.set_held(l.held(), l.stale() | (l.held() & !mine))
        });
    }
    /// Memory is read or written by something other than a cache hit. A
    /// dirty line anywhere holds newer bytes, or will overwrite these.
    fn memory_access(&self, line: u32) -> Option<Hazard> {
        if !self.shared(line) {
            return None;
        }
        let state = self.lines.get(line);
        state.owner().map(|holder| Hazard::Dirty {
            line: line as u64,
            holder,
            pc: state.pc(),
        })
    }
    /// The hazard of writing back the line in `slot`: it is dirty and a bus
    /// master wrote its memory after the store that made it dirty.
    fn write_back_hazard(&self, slot: usize) -> Option<Hazard> {
        let line = self.ways[slot];
        if line == EMPTY || !self.dirty[slot] || !self.shared(line) {
            return None;
        }
        let state = self.lines.get(line);
        (state.owner() == Some(self.core) && state.overwritten()).then(|| Hazard::Overwritten {
            line: line as u64,
            pc: state.pc(),
        })
    }
    /// Drop a line, writing it back if dirty. The model holds no bytes, so a
    /// writeback and a discard differ only in memory contents and in the
    /// write-back the caller charges. Returns the dropped line if it was dirty.
    fn evict(&mut self, slot: usize) -> Option<u32> {
        let victim = std::mem::replace(&mut self.ways[slot], EMPTY);
        let dirty = std::mem::replace(&mut self.dirty[slot], false);
        if victim == EMPTY {
            return None;
        }
        let written = dirty.then_some(victim);
        if !self.shared(victim) {
            return written;
        }
        let (core, mine) = (self.core, self.mine());
        self.lines.update(victim, |l| {
            let l = if l.owner() == Some(core) {
                l.set_owner(None, 0)
            } else {
                l
            };
            l.set_held(l.held() & !mine, l.stale() & !mine)
        });
        written
    }
    /// Write a dirty line back and keep it. Returns the line if it was dirty.
    fn clean(&mut self, slot: usize) -> Option<u32> {
        let line = self.ways[slot];
        if line == EMPTY {
            return None;
        }
        let written = std::mem::replace(&mut self.dirty[slot], false).then_some(line);
        if !self.shared(line) {
            return written;
        }
        let core = self.core;
        self.lines.update(line, |l| {
            if l.owner() == Some(core) {
                l.set_owner(None, 0)
            } else {
                l
            }
        });
        written
    }
    /// Allocate `line`, writing back its victim, without charging the fill.
    fn allocate(&mut self, line: u32) -> Result<usize, Hazard> {
        if let Some(hazard) = self.memory_access(line) {
            return Err(hazard);
        }
        let set = self.set(line);
        let slot = self.slots(set).start + self.next[set] as usize;
        if let Some(hazard) = self.write_back_hazard(slot) {
            return Err(hazard);
        }
        self.next[set] = ((self.next[set] as u32 + 1) % self.geometry().ways) as u8;
        if let Some(victim) = self.evict(slot) {
            let cycles = self.write_back_cycles();
            self.charge(victim, true, cycles);
        }
        self.ways[slot] = line;
        if self.shared(line) {
            let mine = self.mine();
            self.lines
                .update(line, |l| l.set_held(l.held() | mine, l.stale() & !mine));
        }
        Ok(slot)
    }
    /// A demand fill at `now`: the access waits for the port to finish the
    /// fills ahead of it, then for its own line. Returns the slot and the
    /// time the access completes.
    fn fill(&mut self, line: u32, now: u64) -> Result<(usize, u64), Hazard> {
        let slot = self.allocate(line)?;
        let done = self.send_fill(now);
        self.ready[slot] = done;
        self.charge(line, false, done - now);
        Ok((slot, done))
    }
    /// A preload (PLD) of the line holding `physical` at `now`, the current
    /// time from [`Cache::observe_time`]. It allocates the line through the
    /// memory port without waiting for it; it waits only when every preload
    /// linefill is busy. Preloads of uncached memory or of a held line do
    /// nothing.
    pub fn preload(&mut self, policy: Policy, physical: u64) -> Result<Option<Hazard>, String> {
        let Some(timing) = self.timing.filter(|t| t.preload_fills != 0) else {
            return Ok(None);
        };
        let line = (physical >> self.geometry().shift()) as u32;
        if policy == Policy::NonCacheable || self.find(line).is_some() {
            return Ok(None);
        }
        let mut now = self.seen;
        self.preloading.retain(|&done| done > now);
        if self.preloading.len() >= timing.preload_fills as usize {
            let oldest = self.preloading.pop_front().unwrap();
            self.stall(oldest - now);
            now = oldest;
        }
        let slot = match self.allocate(line) {
            Ok(slot) => slot,
            Err(hazard) => return Ok(Some(hazard)),
        };
        let done = self.send_fill(now);
        self.ready[slot] = done;
        self.preloading.push_back(done);
        self.profile.preloads += 1;
        self.charge(line, false, 0);
        self.seen = now;
        Ok(None)
    }
    /// A processor load or store through `policy`. `pc` is read only when a
    /// store makes a line dirty.
    pub fn access(
        &mut self,
        write: bool,
        policy: Policy,
        physical: u64,
        bytes: usize,
        pc: impl Fn() -> Result<u32, String>,
    ) -> Result<Option<Hazard>, String> {
        if policy != Policy::NonCacheable {
            self.profile.accesses += 1;
        }
        // Without a fill in flight, waits need no clock: a demand fill then
        // starts at once and the access stalls for it alone.
        let mut now = self.seen;
        for line in self.lines_of(physical, bytes) {
            let hit = self.find(line);
            if let Some(slot) = hit
                && self.ready[slot] > now
            {
                let wait = self.ready[slot] - now;
                self.stall(wait);
                now += wait;
            }
            let shared = self.shared(line);
            if shared && hit.is_some() && self.lines.get(line).stale() & self.mine() != 0 {
                return Ok(Some(Hazard::Stale { line: line as u64 }));
            }
            match (policy, write, hit) {
                (Policy::NonCacheable, _, _)
                | (Policy::WriteBack | Policy::WriteThrough, true, None) => {
                    if let Some(hazard) = self.memory_access(line) {
                        return Ok(Some(hazard));
                    }
                    if write {
                        self.memory_written(line);
                    }
                }
                (Policy::WriteThrough, true, Some(_)) => self.memory_written(line),
                (_, false, Some(_)) => {}
                (_, false, None) => match self.fill(line, now) {
                    Ok((_, done)) => now = done,
                    Err(hazard) => return Ok(Some(hazard)),
                },
                (Policy::WriteBackAllocate | Policy::WriteBack, true, hit) => {
                    let slot = match hit {
                        Some(slot) => slot,
                        None => match self.fill(line, now) {
                            Ok((slot, done)) => {
                                now = done;
                                slot
                            }
                            Err(hazard) => return Ok(Some(hazard)),
                        },
                    };
                    self.dirty[slot] = true;
                    if shared && self.lines.get(line).owner() != Some(self.core) {
                        let (core, pc) = (self.core, pc()?);
                        let mine = self.mine();
                        self.lines.update(line, |l| {
                            l.set_owner(Some(core), pc)
                                .set_held(l.held(), l.stale() | (l.held() & !mine))
                        });
                    }
                }
            }
        }
        self.seen = now;
        Ok(None)
    }
    /// Maintenance of the line holding `physical`, if this cache holds it.
    pub fn maintain_line(
        &mut self,
        physical: u64,
        clean: bool,
        invalidate: bool,
    ) -> Option<Hazard> {
        let line = (physical >> self.geometry().shift()) as u32;
        let slot = self.find(line)?;
        self.maintain(slot, clean, invalidate)
    }
    /// Maintenance by set and way.
    pub fn maintain_way(
        &mut self,
        set: usize,
        way: usize,
        clean: bool,
        invalidate: bool,
    ) -> Option<Hazard> {
        let slot = self.slots(set).start + way;
        self.maintain(slot, clean, invalidate)
    }
    fn maintain(&mut self, slot: usize, clean: bool, invalidate: bool) -> Option<Hazard> {
        if clean && let Some(hazard) = self.write_back_hazard(slot) {
            return Some(hazard);
        }
        // An invalidate without a clean discards a dirty line unwritten.
        let written = if invalidate {
            self.evict(slot).filter(|_| clean)
        } else if clean {
            self.clean(slot)
        } else {
            None
        };
        if let Some(line) = written {
            let cycles = self.write_back_cycles();
            self.charge(line, true, cycles);
        }
        None
    }
    /// Discard every line, dirty ones unwritten.
    pub fn invalidate_all(&mut self) {
        for slot in 0..self.ways.len() {
            self.evict(slot);
            self.ready[slot] = 0;
        }
        self.preloading.clear();
    }
    /// The held lines by slot, with the dirty PC (or none) and staleness,
    /// and each set's next victim.
    pub fn save(&self) -> Saved {
        let mine = self.mine();
        Saved {
            ways: self
                .ways
                .iter()
                .map(|&line| {
                    if line == EMPTY {
                        return None;
                    }
                    let state = self.lines.get(line);
                    Some((
                        line,
                        (state.owner() == Some(self.core)).then(|| state.pc()),
                        state.stale() & mine != 0,
                    ))
                })
                .collect(),
            next: self.next.clone(),
            dirty: self.dirty.clone(),
            overwritten: {
                let overwritten: Vec<bool> = (0..self.ways.len())
                    .map(|slot| self.write_back_hazard(slot).is_some())
                    .collect();
                if overwritten.contains(&true) {
                    overwritten
                } else {
                    Vec::new()
                }
            },
            pending: self.pending,
            ready: if self.ready.iter().any(|&t| t != 0) {
                self.ready.clone()
            } else {
                Vec::new()
            },
            port: self.port,
            preloading: self.preloading.iter().copied().collect(),
        }
    }
    pub fn restore(&mut self, saved: &Saved) -> Result<(), String> {
        if saved.ways.len() != self.ways.len()
            || saved.next.len() != self.next.len()
            || !saved.dirty.is_empty() && saved.dirty.len() != self.ways.len()
            || !saved.ready.is_empty() && saved.ready.len() != self.ways.len()
            || !saved.overwritten.is_empty() && saved.overwritten.len() != self.ways.len()
        {
            return Err("data-cache snapshot geometry differs".into());
        }
        // Drop this cache's current lines without counting writebacks; the
        // board restores memory itself. Snapshots of the other processors
        // restore their own lines.
        self.invalidate_all();
        let (core, mine) = (self.core, self.mine());
        for (slot, entry) in saved.ways.iter().enumerate() {
            let Some((line, dirty, stale)) = *entry else {
                continue;
            };
            self.ways[slot] = line;
            self.dirty[slot] = saved.dirty.get(slot).copied().unwrap_or(dirty.is_some());
            if !self.shared(line) {
                continue;
            }
            let overwritten = saved.overwritten.get(slot).copied().unwrap_or(false);
            self.lines.update(line, |l| {
                let l = match dirty {
                    Some(pc) if overwritten => l.set_owner(Some(core), pc).set_overwritten(),
                    Some(pc) => l.set_owner(Some(core), pc),
                    None => l,
                };
                let stale = if stale {
                    l.stale() | mine
                } else {
                    l.stale() & !mine
                };
                l.set_held(l.held() | mine, stale)
            });
        }
        self.next = saved.next.clone();
        self.pending = saved.pending;
        if !saved.ready.is_empty() {
            self.ready.copy_from_slice(&saved.ready);
        }
        self.port = saved.port;
        self.seen = 0;
        self.preloading = saved.preloading.iter().copied().collect();
        Ok(())
    }
}

/// A cache's lines for a processor snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    ways: Vec<Option<(u32, Option<u32>, bool)>>,
    next: Vec<u8>,
    /// Each way's dirty bit; empty in a snapshot of a cache that only
    /// checked coherence, whose dirty lines are the ones with a PC.
    #[serde(default)]
    dirty: Vec<bool>,
    /// Each way's dirty line whose memory a bus master wrote after it became
    /// dirty; empty when there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    overwritten: Vec<bool>,
    /// Timed entries not yet charged to execution.
    #[serde(default)]
    pending: u64,
    /// Each way's ready time, empty when every line is ready. Snapshots are
    /// taken between runs, so times count from the next run's start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ready: Vec<u64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    port: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    preloading: Vec<u64>,
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Instructions the cache model consumes.
pub(crate) enum Operation {
    /// SCTLR and MPU writes change cacheability.
    Attributes,
    Line {
        clean: bool,
        invalidate: bool,
    },
    Way {
        clean: bool,
        invalidate: bool,
    },
    InvalidateAll,
}
pub(crate) fn operation(opc1: u32, crn: u32, crm: u32, opc2: u32) -> Option<Operation> {
    let kind = |crm| match crm {
        6 => Some((false, true)),
        10 | 11 => Some((true, false)),
        14 => Some((true, true)),
        _ => None,
    };
    match (opc1, crn, crm, opc2) {
        (0, 1, 0, 0) | (0, 6, _, _) => Some(Operation::Attributes),
        // DCIMVAC, DCCMVAC, DCCMVAU, DCCIMVAC.
        (0, 7, crm, 1) => {
            kind(crm).map(|(clean, invalidate)| Operation::Line { clean, invalidate })
        }
        // DCISW, DCCSW, DCCISW.
        (0, 7, crm @ (6 | 10 | 14), 2) => {
            kind(crm).map(|(clean, invalidate)| Operation::Way { clean, invalidate })
        }
        // Cortex-R4/R5 invalidate all data cache.
        (0, 15, 5, 0) => Some(Operation::InvalidateAll),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
