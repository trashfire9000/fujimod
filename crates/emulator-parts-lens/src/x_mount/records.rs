//! Generated record bytes of an invented lens.
//!
//! The identification record and the lens-data catalog are generated from the
//! lens identity and optics. A captured lens carries the real files instead.
use super::{
    Axis, CATALOG_BLOCK_BYTES, Description, IDENTIFICATION_BYTES, Identity, Motion, NOMINAL_F,
    Optics, Protocol, ReadCatalog, Source, thirds,
};
use std::path::Path;

struct GeneratedIdentity<'a> {
    model: &'a str,
    code: [u8; 8],
    class: [u8; 8],
    focal: (u16, u16),
    f_numbers: (u16, u16, u16),
    ois: bool,
    aperture_ring: bool,
    focus: Axis,
    aperture: Axis,
    closest_cm: u16,
    serial: [u8; 10],
    zoom_steps: u8,
}

fn ascii<const N: usize>(value: &str, field: &str) -> Result<[u8; N], String> {
    let bytes = value.as_bytes();
    if bytes.len() > N || !bytes.is_ascii() {
        return Err(format!("lens {field} must be at most {N} ASCII bytes"));
    }
    let mut out = [0u8; N];
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(out)
}

fn tenths(value: f64, field: &str) -> Result<u16, String> {
    let scaled = (value * 10.0).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > f64::from(u16::MAX) {
        return Err(format!("lens {field} is outside its range"));
    }
    Ok(scaled as u16)
}

pub(super) fn generate(
    identity: &Identity,
    optics: &Optics,
    motion: &Motion,
    name: &str,
) -> Result<(Vec<u8>, Option<Vec<u8>>, Vec<ReadCatalog>), String> {
    let protocol = identity.protocol.as_ref().map(protocol_bytes).transpose()?;
    let identity = GeneratedIdentity {
        model: name,
        code: ascii::<8>(&identity.model_code, "model code")?,
        class: ascii::<8>(&identity.class_code, "class code")?,
        focal: (
            tenths(optics.focal_mm[0], "focal length")?,
            tenths(optics.focal_mm[1], "focal length")?,
        ),
        f_numbers: (
            tenths(optics.widest_f[0], "widest F-number")?,
            tenths(optics.widest_f[1], "widest F-number")?,
            tenths(optics.smallest_f, "smallest F-number")?,
        ),
        ois: optics.stabilizer,
        aperture_ring: optics.aperture_ring,
        focus: motion.focus,
        aperture: motion.aperture,
        closest_cm: optics.closest_focus_cm,
        serial: ascii::<10>(&identity.serial, "serial")?,
        zoom_steps: identity.zoom_steps.clamp(1, 100),
    };
    let mut identification = record(&identity);
    let mut command_families: &[u8] = &[];
    if let Some((revision, families)) = &protocol {
        // A current lens names itself at +0x10 (the XP4 lens manager reads
        // it there) and reports its revisions and protocol version.
        identification[0x10..0x50].fill(0);
        let name = identity.model.as_bytes();
        let n = name.len().min(0x40);
        identification[0x10..0x10 + n].copy_from_slice(&name[..n]);
        identification[0x5a..0x68].copy_from_slice(revision);
        identification[IDENTIFICATION_BYTES - 1] = identification[..IDENTIFICATION_BYTES - 1]
            .iter()
            .fold(0u8, |sum, byte| sum.wrapping_sub(*byte));
        command_families = families;
    }
    Ok((
        identification,
        Some(extended_record()),
        vec![ReadCatalog {
            selector: 6,
            attributes: 0,
            data: identity.lens_data(command_families),
        }],
    ))
}

/// Write the record files an invented description names into `directory`.
pub fn write_generated_records(description: &Description, directory: &Path) -> Result<(), String> {
    if description.source != Source::Invented {
        return Err("only an invented lens has generated records".into());
    }
    let identity = description
        .identity
        .as_ref()
        .ok_or("an invented lens needs an identity")?;
    let (identification, extended, catalogs) = generate(
        identity,
        &description.optics,
        &description.motion,
        &description.name,
    )?;
    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let write = |name: &str, bytes: &[u8]| -> Result<(), String> {
        let path = directory.join(name);
        let compressed = zstd::encode_all(bytes, 19).map_err(|error| error.to_string())?;
        std::fs::write(&path, compressed).map_err(|error| format!("{}: {error}", path.display()))
    };
    write(&description.records.identification, &identification)?;
    if let (Some(name), Some(bytes)) = (&description.records.extended, &extended) {
        write(name, bytes)?;
    }
    for (file, catalog) in description.records.catalogs.iter().zip(&catalogs) {
        if file.selector != catalog.selector {
            return Err(format!(
                "lens {} catalog file selector {} differs from its description",
                description.id, file.selector
            ));
        }
        write(&file.data, &catalog.data)?;
    }
    Ok(())
}

/// The command families bitmap at lens data 0x7200bf, as the captured
/// XF23mmF1.4 R and the XF16-80 records give it.
const COMMAND_FAMILY_BYTES: usize = 50;

/// A declared protocol's record revision (14 bytes) and command families.
fn protocol_bytes(protocol: &Protocol) -> Result<([u8; 14], Vec<u8>), String> {
    let hex = |text: &str, field: &str| -> Result<Vec<u8>, String> {
        if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("lens protocol {field} must be hex bytes"));
        }
        Ok((0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect())
    };
    let revision: [u8; 14] = hex(&protocol.record_revision, "record revision")?
        .try_into()
        .map_err(|_| "lens protocol record revision must be 14 bytes".to_string())?;
    let families = hex(&protocol.command_families, "command families")?;
    if families.len() != COMMAND_FAMILY_BYTES {
        return Err(format!(
            "lens protocol command families must be {COMMAND_FAMILY_BYTES} bytes"
        ));
    }
    Ok((revision, families))
}

fn record(identity: &GeneratedIdentity<'_>) -> Vec<u8> {
    let mut r = vec![0u8; IDENTIFICATION_BYTES];
    let mut put = |offset: usize, value: u16| {
        r[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
    };
    put(0x68, identity.focal.0);
    put(0x6a, identity.focal.1);
    put(0x6c, identity.f_numbers.0);
    put(0x6e, identity.f_numbers.1);
    put(0x70, identity.f_numbers.2);
    put(0x72, identity.focus.max as u16);
    put(0x74, identity.aperture.max as u16);
    put(0x76, identity.closest_cm);
    r[0x00..0x08].copy_from_slice(&identity.code);
    r[0x08..0x10].copy_from_slice(&identity.class);
    r[0x10..0x18].copy_from_slice(&identity.class);
    r[0x50..0x5a].copy_from_slice(&identity.serial);
    r[0x48] = u8::from(identity.ois) | (u8::from(identity.aperture_ring) << 1);
    r[0x62] = 1; // protocol version 1.00 (table 0x1971540 row 0)
    r[0x63] = 0;
    // Bit 1: the body sets the aperture, as for a lens without an aperture
    // ring. The X-E2 4.11 reads it at lens attach (0x009673c8) and, set,
    // gives the rear command dial the aperture; the captured XF23mmF1.4 R,
    // which has a ring, clears it.
    r[0x64] = if identity.aperture_ring { 0 } else { 0x02 };
    r[0x65] = 0x02; // extended record present
    let name = identity.model.as_bytes();
    let n = name.len().min(32);
    r[0x20..0x20 + n].copy_from_slice(&name[..n]);
    r[0x40..0x48].copy_from_slice(b"FUJIFILM");
    let sum = r[..IDENTIFICATION_BYTES - 1]
        .iter()
        .fold(0u8, |s, b| s.wrapping_add(*b));
    r[IDENTIFICATION_BYTES - 1] = sum.wrapping_neg();
    r
}

fn extended_record() -> Vec<u8> {
    let mut r = vec![0u8; IDENTIFICATION_BYTES];
    r[0] = 1;
    r[IDENTIFICATION_BYTES - 1] = 0xff;
    r
}

/// The 35 mm-equivalent focal lengths of an APS-C body, in 0.1 mm, for
/// optical focal lengths in 0.1 mm: 1.5 times the focal length, to the
/// nearest whole millimeter, halves up. A captured XF23mm F1.4 R record holds
/// 230 in its optical table (0x722134) and 350 in this one (0x7221fd).
fn equivalent_35mm(focal: &[u16]) -> Vec<u16> {
    focal
        .iter()
        .map(|&f| ((u32::from(f) * 3 + 10) / 20 * 10).min(u32::from(u16::MAX)) as u16)
        .collect()
}

impl GeneratedIdentity<'_> {
    /// Zoom step `z`: focal length in 0.1 mm (geometric interpolation) and
    /// the widest aperture as a 1/3-stop index from F1.
    fn zoom_step(&self, z: usize) -> (u16, u8) {
        let last = (self.zoom_steps.max(1) - 1) as f64;
        let t = if last == 0. { 0. } else { z as f64 / last };
        let (short, long) = (self.focal.0 as f64, self.focal.1 as f64);
        let focal = (short * (long / short).powf(t)).round() as u16;
        let (open_short, open_long) = (thirds(self.f_numbers.0), thirds(self.f_numbers.1));
        let open = (open_short as f64 + (open_long as f64 - open_short as f64) * t).round() as u8;
        (focal, open)
    }

    /// Catalog 6, the lens data the X-T5 body stores in its configuration
    /// memory. Content is generated from this identity; the layout is what the
    /// body reads (static, 4.31 image).
    fn lens_data(&self, command_bitmap: &[u8]) -> Vec<u8> {
        const LENS_BLOCKS: u16 = 39;
        let blocks = LENS_BLOCKS + 4;
        let mut data = vec![0u8; blocks as usize * CATALOG_BLOCK_BYTES];
        let at = |config: u32| -> usize {
            match config {
                0x722000.. => (config - 0x722000) as usize,
                _ => LENS_BLOCKS as usize * CATALOG_BLOCK_BYTES + (config - 0x720000) as usize,
            }
        };
        let mut put = |config: u32, bytes: &[u8]| {
            let offset = at(config);
            data[offset..offset + bytes.len()].copy_from_slice(bytes);
        };
        let le = |values: &[u16]| {
            values
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        put(0x720000, &self.class);
        put(0x720014, &self.serial);
        put(0x720038, b"FUJIFILM");
        let name = self.model.as_bytes();
        put(0x72004a, &name[..name.len().min(63)]);
        if !command_bitmap.is_empty() {
            put(0x7200bf, command_bitmap);
        }
        let steps = self.zoom_steps.clamp(1, 100) as usize;
        let open_short = thirds(self.f_numbers.0);
        let smallest = thirds(self.f_numbers.2);
        let count = (smallest.saturating_sub(open_short) + 1).min(31) as usize;
        put(0x720f80, &[steps as u8]);
        put(0x720f82, &[count as u8]);
        let zoom: Vec<(u16, u8)> = (0..steps).map(|z| self.zoom_step(z)).collect();
        let focal: Vec<u16> = zoom.iter().map(|(f, _)| *f).collect();
        put(0x722134, &le(&focal));
        put(0x7221fd, &le(&equivalent_35mm(&focal)));
        put(
            0x7222c8,
            &zoom
                .iter()
                .map(|(_, open)| open - open_short)
                .collect::<Vec<_>>(),
        );
        put(0x72232d, &vec![(count - 1) as u8; steps]);
        let f_numbers: Vec<u16> = (0..count)
            .map(|c| NOMINAL_F[open_short as usize + c])
            .collect();
        put(0x722530, &le(&f_numbers));
        let mut index = vec![0xffu8; 31 * steps];
        let mut av = vec![0u16; 31 * steps];
        for z in 0..steps {
            for c in 0..count {
                index[31 * z + c] = c as u8;
                av[31 * z + c] = (((open_short as u32 + c as u32) * 1000 + 1) / 3) as u16;
            }
        }
        put(0x734600, &index);
        put(0x732400, &le(&av));
        let travel = (self.focus.max - self.focus.min) as u32;
        let infinity = self.focus.min as i32 + (travel / 20) as i32;
        put(0x720317, &le(&vec![infinity as u16; steps]));
        let span = travel * 9 / 10;
        let offsets = [span / 8, span / 2, span * 17 / 18, span, span, span];
        for (table, offset) in [
            0x7203e0u32,
            0x7204a9,
            0x720572,
            0x72063b,
            0x720704,
            0x7207cd,
        ]
        .iter()
        .zip(offsets)
        {
            put(*table, &le(&vec![offset as u16; steps]));
        }
        for table in [0x7207f7u32, 0x7208c0, 0x720989] {
            put(table, &le(&vec![offsets[2] as u16; steps]));
        }
        put(0x720a6b, &le(&vec![self.focus.min as u16; steps]));
        put(0x7209a2, &le(&vec![self.focus.max as u16; steps]));
        for table in [0x720cd2u32, 0x720d9b, 0x720b40, 0x720c09] {
            put(table, &le(&vec![(travel / 80) as u16; steps]));
        }
        let scan = (travel * 3 / 2).min(0x7ffe) as u16;
        for table in [
            0x721674u32,
            0x7216c4,
            0x721714,
            0x721764,
            0x7217b4,
            0x721804,
            0x721854,
            0x7218a4,
            0x7218f4,
            0x721944,
            0x721994,
            0x7219e4,
            0x721a34,
            0x721a84,
        ] {
            put(table, &le(&vec![scan; steps]));
        }
        let fastest = (self.focus.units_per_ms as u32 * 1000).min(0x7ffe) as u16;
        put(0x7215a6, &le(&[fastest, fastest]));
        put(0x721213, &[steps as u8]);
        put(0x722640, &le(&[1000]));
        let near_units = f64::from(offsets[2].max(1));
        let closest_mm = f64::from(self.closest_cm) * 10.;
        let curve: Vec<u16> = zoom
            .iter()
            .flat_map(|(focal, _)| {
                let f = f64::from(*focal) / 10.;
                let shift_mm = f * f / (closest_mm - f).max(f);
                let value = (shift_mm * 100_000. / near_units)
                    .round()
                    .clamp(1., 65_535.) as u16;
                [value; 11]
            })
            .collect();
        put(0x731b00, &le(&curve));
        let step = (span / 20).max(1);
        put(0x722643, &le(&vec![step as u16; steps]));
        // The focus distance table the X-Processor 4 bodies build their
        // distance-to-position rows from: per zoom step, 19 subject distances
        // in millimeters, one for each focus position step * k (k = 1..19),
        // after the infinity point at position 0. The focus extension of a
        // thin lens, f^2 / (d - f), is taken as proportional to the position,
        // reaching the closest focus at the last point, so the distances fall
        // from the far end to the closest focus at every focal length.
        let distances: Vec<u16> = zoom
            .iter()
            .flat_map(|(focal, _)| {
                let f = f64::from(*focal) / 10.;
                let near = closest_mm.max(2. * f);
                (1..=19u32).map(move |k| {
                    (f + (near - f) * 19. / f64::from(k))
                        .round()
                        .clamp(1., 65_534.) as u16
                })
            })
            .collect();
        put(0x72b100, &le(&distances));
        let grid: Vec<u16> = (1..=6u32).map(|k| (span * k / 6) as u16).collect();
        put(0x72c000, &le(&grid.repeat(steps)));
        // The X-T5 requires the 0xaa55 marker at +0x47 of the first of the
        // last four blocks of selector 6.
        let marker = LENS_BLOCKS as usize * CATALOG_BLOCK_BYTES + 0x47;
        data[marker] = 0x55;
        data[marker + 1] = 0xaa;
        data
    }
}
