//! Crux state machine and property formatting for the Record (live view) tab.
pub(crate) mod worker;

use crux_core::capability::Operation;
use facet::Facet;
use fujimod_ptp::{Property, PropertyForm, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_FOCUS_COLUMNS: u8 = 13;
pub const DEFAULT_FOCUS_ROWS: u8 = 7;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum RecordTransport {
    #[default]
    PersonalHotspot,
    CameraRemoteAp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum RecordPhase {
    #[default]
    Idle,
    Connecting,
    Live,
    Capturing,
    Recording,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Facet)]
pub struct FocusPoint {
    pub column: u8,
    pub row: u8,
}

/// One value the camera offers for a setting, with its display name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Facet)]
pub struct RecordOption {
    pub value: u32,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Facet)]
pub struct RecordControl {
    pub code: u16,
    pub label: String,
    pub value: String,
    pub writable: bool,
    /// The values the camera's descriptor offers, in camera order; empty when
    /// the camera only reports the current value.
    pub options: Vec<RecordOption>,
}

/// The camera's values, grouped by how the Record screen presents them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Facet)]
pub struct RecordControls {
    /// Shutter, aperture, exposure compensation, ISO and white balance.
    pub exposure: Vec<RecordControl>,
    /// Picture and shooting settings: film simulation, flash and self-timer.
    pub settings: Vec<RecordControl>,
    /// Read-only camera status: exposure mode, focus mode, battery and shots left.
    pub readouts: Vec<RecordControl>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum RecordCommand {
    Shutter,
    ToggleMovie,
    StepShutter(bool),
    StepAperture(bool),
    StepCompensation(bool),
    StepProperty {
        code: u16,
        increment: bool,
    },
    /// Set a property to one of the values its descriptor offers.
    SetProperty {
        code: u16,
        value: u32,
    },
    Focus {
        column: u8,
        row: u8,
    },
    UnlockFocus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum RecordInput {
    SelectTransport(RecordTransport),
    Start,
    Stop,
    Command(RecordCommand),
    StateChanged {
        phase: RecordPhase,
        camera: Option<String>,
        status: String,
        controls: RecordControls,
        frame_count: u64,
        is_recording: bool,
    },
    Failed(String),
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum RecordEffect {
    Start {
        transport: RecordTransport,
        wifi: Option<u32>,
        destination: String,
        camera: Option<String>,
        address: Option<String>,
    },
    Stop,
    Command(RecordCommand),
}

impl Operation for RecordEffect {
    type Output = ();
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Facet)]
pub struct RecordScreen {
    pub transport: RecordTransport,
    pub phase: RecordPhase,
    pub camera: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub can_start: bool,
    pub can_stop: bool,
    pub can_shoot: bool,
    pub can_select_transport: bool,
    pub is_recording: bool,
    pub recording_seconds: u32,
    pub frame_count: u64,
    pub focus_columns: u8,
    pub focus_rows: u8,
    pub focus_point: Option<FocusPoint>,
    pub controls: Vec<RecordControl>,
    pub settings: Vec<RecordControl>,
    pub readouts: Vec<RecordControl>,
}

#[derive(Default)]
pub struct Recorder {
    transport: RecordTransport,
    phase: RecordPhase,
    camera: Option<String>,
    status: String,
    error: Option<String>,
    controls: Vec<RecordControl>,
    settings: Vec<RecordControl>,
    readouts: Vec<RecordControl>,
    frame_count: u64,
    is_recording: bool,
    recording_ticks: u32,
    focus_point: Option<FocusPoint>,
    studio: bool,
}

impl Recorder {
    #[cfg(any(test, feature = "studio"))]
    pub fn studio() -> Self {
        Self {
            transport: RecordTransport::PersonalHotspot,
            phase: RecordPhase::Live,
            camera: Some("X70".into()),
            status: "Live".into(),
            error: None,
            controls: vec![
                studio_control(0x500d, "Shutter", "1/250", &[]),
                studio_control(0x5007, "Aperture", "f/2.8", &[]),
                studio_control(0x5010, "EV", "0.0", &[]),
                studio_control(0x500f, "ISO", "400", &[]),
                studio_control(0x5005, "WB", "Auto", &[]),
            ],
            settings: vec![
                studio_control(
                    0xd001,
                    "Film",
                    "PROVIA/STANDARD",
                    &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
                ),
                studio_control(
                    0x500c,
                    "Flash",
                    "Suppressed Flash",
                    &[1, 2, 0x8001, 0x8006, 0x8008],
                ),
                studio_control(0x5012, "Timer", "Off", &[0, 2, 4]),
            ],
            readouts: vec![
                studio_readout(0x500e, 2),
                studio_readout(0x500a, 0x8001),
                studio_readout(0xd242, 4),
                studio_readout(0xd229, 883),
            ],
            frame_count: 120,
            is_recording: false,
            recording_ticks: 0,
            focus_point: Some(FocusPoint { column: 7, row: 4 }),
            studio: true,
        }
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.phase, RecordPhase::Idle)
    }

    pub fn is_recording(&self) -> bool {
        self.is_recording
    }

    pub fn pulse(&mut self) -> bool {
        if self.is_recording {
            self.recording_ticks = self.recording_ticks.saturating_add(1);
            true
        } else {
            false
        }
    }

    pub fn update(
        &mut self,
        input: RecordInput,
        wifi: Option<u32>,
        destination: String,
        camera: Option<String>,
        address: Option<String>,
    ) -> (Option<RecordEffect>, bool) {
        match input {
            RecordInput::SelectTransport(transport) => {
                if !self.is_active() {
                    self.transport = transport;
                    self.error = None;
                }
                (None, false)
            }
            RecordInput::Start => {
                if self.is_active() {
                    return (None, false);
                }
                self.error = None;
                self.frame_count = 0;
                self.is_recording = false;
                self.recording_ticks = 0;
                self.focus_point = None;
                if self.studio {
                    self.phase = RecordPhase::Live;
                    self.camera = camera.or_else(|| Some("X70".into()));
                    self.status = "Live".into();
                    return (None, false);
                }
                self.phase = RecordPhase::Connecting;
                self.status = match self.transport {
                    RecordTransport::PersonalHotspot => {
                        "Waiting for camera on Personal Hotspot…".into()
                    }
                    RecordTransport::CameraRemoteAp => "Connecting to Camera Remote…".into(),
                };
                let stop_sync = self.transport == RecordTransport::PersonalHotspot;
                (
                    Some(RecordEffect::Start {
                        transport: self.transport,
                        wifi,
                        destination,
                        camera,
                        address,
                    }),
                    stop_sync,
                )
            }
            RecordInput::Stop => {
                if !self.is_active() {
                    return (None, false);
                }
                if self.studio {
                    self.phase = RecordPhase::Idle;
                    self.is_recording = false;
                    self.recording_ticks = 0;
                    self.status.clear();
                    return (None, false);
                }
                self.phase = RecordPhase::Stopping;
                self.status = "Stopping live view…".into();
                (Some(RecordEffect::Stop), false)
            }
            RecordInput::Command(command) => {
                if !matches!(self.phase, RecordPhase::Live | RecordPhase::Recording) {
                    return (None, false);
                }
                let command = match command {
                    RecordCommand::Focus { column, row } => {
                        let column = column.clamp(1, DEFAULT_FOCUS_COLUMNS);
                        let row = row.clamp(1, DEFAULT_FOCUS_ROWS);
                        self.focus_point = Some(FocusPoint { column, row });
                        RecordCommand::Focus { column, row }
                    }
                    RecordCommand::UnlockFocus => {
                        self.focus_point = None;
                        RecordCommand::UnlockFocus
                    }
                    other => other,
                };
                if self.studio {
                    match command {
                        RecordCommand::ToggleMovie => {
                            self.is_recording = !self.is_recording;
                            self.recording_ticks = 0;
                            self.phase = if self.is_recording {
                                RecordPhase::Recording
                            } else {
                                RecordPhase::Live
                            };
                            self.status = if self.is_recording {
                                "Recording".into()
                            } else {
                                "Live".into()
                            };
                        }
                        RecordCommand::Shutter => {
                            self.status = "Photo captured".into();
                        }
                        RecordCommand::StepShutter(inc) => {
                            step_studio_control(
                                &mut self.controls,
                                0x500d,
                                &["1/30", "1/60", "1/125", "1/250", "1/500", "1/1000"],
                                inc,
                            );
                        }
                        RecordCommand::StepAperture(inc) => {
                            step_studio_control(
                                &mut self.controls,
                                0x5007,
                                &["f/2.8", "f/4", "f/5.6", "f/8", "f/11", "f/16"],
                                inc,
                            );
                        }
                        RecordCommand::StepCompensation(inc) => {
                            step_studio_control(
                                &mut self.controls,
                                0x5010,
                                &["-1.0", "-0.7", "-0.3", "0.0", "+0.3", "+0.7", "+1.0"],
                                inc,
                            );
                        }
                        RecordCommand::SetProperty { code, value } => {
                            for control in self.controls.iter_mut().chain(self.settings.iter_mut())
                            {
                                if control.code == code
                                    && let Some(option) =
                                        control.options.iter().find(|o| o.value == value)
                                {
                                    control.value = option.label.clone();
                                }
                            }
                        }
                        RecordCommand::StepProperty { code, increment } => match code {
                            0x500f | 0xd02a => step_studio_control(
                                &mut self.controls,
                                code,
                                &["200", "400", "800", "1600", "3200", "6400"],
                                increment,
                            ),
                            0x5005 => step_studio_control(
                                &mut self.controls,
                                code,
                                &[
                                    "Auto",
                                    "Daylight",
                                    "Shade",
                                    "Fluorescent 1",
                                    "Incandescent",
                                    "Custom",
                                ],
                                increment,
                            ),
                            _ => {}
                        },
                        _ => {}
                    }
                    return (None, false);
                }
                match command {
                    RecordCommand::Shutter if !self.is_recording => {
                        self.phase = RecordPhase::Capturing;
                        self.status = "Capturing…".into();
                    }
                    _ => {}
                }
                (Some(RecordEffect::Command(command)), false)
            }
            RecordInput::StateChanged {
                phase,
                camera,
                status,
                controls,
                frame_count,
                is_recording,
            } => {
                if !is_recording || !self.is_recording {
                    self.recording_ticks = 0;
                }
                self.phase = phase;
                if camera.is_some() {
                    self.camera = camera;
                }
                self.status = status;
                if !controls.exposure.is_empty() {
                    self.controls = controls.exposure;
                }
                if !controls.settings.is_empty() {
                    self.settings = controls.settings;
                }
                if !controls.readouts.is_empty() {
                    self.readouts = controls.readouts;
                }
                self.frame_count = frame_count;
                self.is_recording = is_recording;
                self.error = None;
                (None, false)
            }
            RecordInput::Failed(message) => {
                self.error = Some(message);
                if matches!(self.phase, RecordPhase::Capturing) {
                    self.phase = if self.is_recording {
                        RecordPhase::Recording
                    } else {
                        RecordPhase::Live
                    };
                }
                (None, false)
            }
            RecordInput::Ended => {
                self.phase = RecordPhase::Idle;
                self.is_recording = false;
                self.recording_ticks = 0;
                self.status.clear();
                (None, false)
            }
        }
    }

    pub fn view(&self) -> RecordScreen {
        let active = self.is_active();
        RecordScreen {
            transport: self.transport,
            phase: self.phase,
            camera: self.camera.clone(),
            status: self.status.clone(),
            error: self.error.clone(),
            can_start: !active,
            can_stop: active && self.phase != RecordPhase::Stopping,
            can_shoot: matches!(self.phase, RecordPhase::Live | RecordPhase::Recording),
            can_select_transport: !active,
            is_recording: self.is_recording,
            recording_seconds: self.recording_ticks / 2,
            frame_count: self.frame_count,
            focus_columns: DEFAULT_FOCUS_COLUMNS,
            focus_rows: DEFAULT_FOCUS_ROWS,
            focus_point: self.focus_point,
            controls: self.controls.clone(),
            settings: self.settings.clone(),
            readouts: self.readouts.clone(),
        }
    }
}

#[cfg(any(test, feature = "studio"))]
fn studio_control(code: u16, label: &str, value: &str, options: &[u32]) -> RecordControl {
    RecordControl {
        code,
        label: label.into(),
        value: value.into(),
        writable: true,
        options: options
            .iter()
            .map(|&value| RecordOption {
                value,
                label: format_raw_value(code, value),
            })
            .collect(),
    }
}

#[cfg(any(test, feature = "studio"))]
fn studio_readout(code: u16, raw: u32) -> RecordControl {
    RecordControl {
        code,
        label: control_label(code).unwrap_or_default().into(),
        value: format_raw_value(code, raw),
        writable: false,
        options: Vec::new(),
    }
}

const EXPOSURE: &[(u16, u16)] = &[
    (0x500d, 0xd219), // Shutter speed
    (0x5007, 0xd218), // Aperture
    (0x5010, 0x5010), // Exposure compensation
    (0x500f, 0xd02a), // ISO
    (0x5005, 0x5005), // White balance
];
const SETTINGS: &[(u16, u16)] = &[
    (0xd001, 0xd001), // Film simulation
    (0x500c, 0x500c), // Flash mode
    (0x5012, 0x5012), // Self-timer
];
const READOUTS: &[(u16, u16)] = &[
    (0x500e, 0x500e), // Exposure mode
    (0x500a, 0x500a), // Focus mode
    (0xd242, 0xd242), // Battery
    (0xd229, 0xd229), // Shots remaining
];

struct Tracked {
    value: String,
    writable: bool,
    options: Vec<RecordOption>,
}

/// The camera values the Record screen shows, from descriptors and D212 changes.
pub(crate) struct ControlTracker {
    values: BTreeMap<u16, Tracked>,
}

impl ControlTracker {
    pub(crate) fn new() -> Self {
        Self {
            values: BTreeMap::new(),
        }
    }

    pub(crate) fn apply_properties(&mut self, properties: &[Property]) {
        for prop in properties {
            self.apply_property(prop);
        }
    }

    pub(crate) fn apply_property(&mut self, prop: &Property) {
        if control_label(prop.code).is_none() {
            return;
        }
        let options = match &prop.form {
            PropertyForm::Enumeration(values) => values
                .iter()
                .filter_map(raw_value)
                .map(|value| RecordOption {
                    value,
                    label: format_raw_value(prop.code, value),
                })
                .collect(),
            _ => Vec::new(),
        };
        self.values.insert(
            prop.code,
            Tracked {
                value: format_property_value(prop.code, &prop.current),
                writable: prop.writable,
                options,
            },
        );
    }

    pub(crate) fn apply_changes(&mut self, changes: &[(u16, u32)]) {
        for &(code, raw) in changes {
            if control_label(code).is_none() {
                continue;
            }
            let value = format_raw_value(code, raw);
            match self.values.get_mut(&code) {
                Some(tracked) => tracked.value = value,
                None => {
                    self.values.insert(
                        code,
                        Tracked {
                            value,
                            writable: !READOUTS.iter().any(|&(c, _)| c == code),
                            options: Vec::new(),
                        },
                    );
                }
            }
        }
    }

    pub(crate) fn apply_value(&mut self, code: u16, value: &Value, writable: bool) {
        if control_label(code).is_none() {
            return;
        }
        let value = format_property_value(code, value);
        match self.values.get_mut(&code) {
            Some(tracked) => {
                tracked.value = value;
                tracked.writable = writable;
            }
            None => {
                self.values.insert(
                    code,
                    Tracked {
                        value,
                        writable,
                        options: Vec::new(),
                    },
                );
            }
        }
    }

    pub(crate) fn snapshot(&self) -> RecordControls {
        RecordControls {
            exposure: self.pick(EXPOSURE),
            settings: self.pick(SETTINGS),
            readouts: self.pick(READOUTS),
        }
    }

    fn pick(&self, order: &[(u16, u16)]) -> Vec<RecordControl> {
        let mut controls = Vec::new();
        for &(primary, alt) in order {
            let entry = self
                .values
                .get(&primary)
                .map(|v| (primary, v))
                .or_else(|| self.values.get(&alt).map(|v| (alt, v)));
            if let Some((code, tracked)) = entry
                && let Some(label) = control_label(code)
            {
                controls.push(RecordControl {
                    code,
                    label: label.into(),
                    value: tracked.value.clone(),
                    writable: tracked.writable,
                    options: tracked.options.clone(),
                });
            }
        }
        controls
    }
}

fn control_label(code: u16) -> Option<&'static str> {
    match code {
        0x500d | 0xd219 => Some("Shutter"),
        0x5007 | 0xd218 => Some("Aperture"),
        0x5010 => Some("EV"),
        0x500f | 0xd02a => Some("ISO"),
        0x5005 => Some("WB"),
        0xd001 => Some("Film"),
        0x500c => Some("Flash"),
        0x5012 => Some("Timer"),
        0x500e => Some("Mode"),
        0x500a => Some("Focus"),
        0xd242 => Some("Battery"),
        0xd229 => Some("Shots"),
        _ => None,
    }
}

pub(crate) fn raw_value(value: &Value) -> Option<u32> {
    match *value {
        Value::U8(v) => Some(u32::from(v)),
        Value::I8(v) => Some(v as i32 as u32),
        Value::U16(v) => Some(u32::from(v)),
        Value::I16(v) => Some(v as i32 as u32),
        Value::U32(v) => Some(v),
        Value::I32(v) => Some(v as u32),
        _ => None,
    }
}

fn format_property_value(code: u16, value: &Value) -> String {
    match raw_value(value) {
        Some(raw) => format_raw_value(code, raw),
        None => "—".into(),
    }
}

/// Film simulations by their PTP 0xD001 value, as the camera names them.
const FILM_SIMULATIONS: &[&str] = &[
    "PROVIA/STANDARD",
    "Velvia/VIVID",
    "ASTIA/SOFT",
    "PRO Neg. Hi",
    "PRO Neg. Std",
    "MONOCHROME",
    "MONOCHROME+Ye FILTER",
    "MONOCHROME+R FILTER",
    "MONOCHROME+G FILTER",
    "SEPIA",
    "CLASSIC CHROME",
    "ACROS",
    "ACROS+Ye FILTER",
    "ACROS+R FILTER",
    "ACROS+G FILTER",
    "ETERNA/CINEMA",
    "CLASSIC Neg.",
    "ETERNA BLEACH BYPASS",
    "NOSTALGIC Neg.",
    "REALA ACE",
];

fn format_raw_value(code: u16, raw: u32) -> String {
    match code {
        0x5007 | 0xd218 => {
            if raw == 0 {
                "Auto".into()
            } else {
                let f = f64::from(raw) / 100.0;
                format!("f/{f:.1}").trim_end_matches(".0").to_owned()
            }
        }
        0x5010 => {
            let signed = raw as i16;
            if signed == 0 {
                "0.0".into()
            } else {
                let ev = f64::from(signed) / 1000.0;
                format!("{ev:+.1}")
            }
        }
        0x500f | 0xd02a => {
            // EXR II flags Auto with its maximum (bit 31) and extended
            // sensitivities L/H (bit 30); X70 1.10 offers both.
            let iso = raw & 0x00ff_ffff;
            if raw == 0xffff || raw == 0xffff_ffff || iso == 0 {
                "Auto".into()
            } else if raw & 0xc000_0000 == 0x8000_0000 {
                format!("Auto {iso}")
            } else if raw & 0xc000_0000 == 0x4000_0000 {
                format!("{}{iso}", if iso < 200 { "L" } else { "H" })
            } else {
                iso.to_string()
            }
        }
        0x500d | 0xd219 => {
            if raw == 0 || raw == 0xffff_ffff {
                "Auto".into()
            } else if raw >= 10_000 {
                let secs = f64::from(raw) / 10_000.0;
                format!("{secs:.1}s").replace(".0s", "s")
            } else {
                let denom = (10_000.0 / f64::from(raw)).round() as u32;
                format!("1/{denom}")
            }
        }
        0x5005 => match raw as u16 {
            0x0002 => "Auto".into(),
            0x0004 => "Daylight".into(),
            0x0006 => "Incandescent".into(),
            0x8001 => "Fluorescent 1".into(),
            0x8002 => "Fluorescent 2".into(),
            0x8003 => "Fluorescent 3".into(),
            0x8006 => "Shade".into(),
            0x800a => "Custom".into(),
            0x800d => "Kelvin".into(),
            other => format!("0x{other:04x}"),
        },
        0xd001 => usize::try_from(raw)
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| FILM_SIMULATIONS.get(i))
            .map_or_else(|| format!("Film {raw}"), |name| (*name).into()),
        // X70 1.10 flash codes from its flash-mode table at 0x013c1974; the
        // remote offers the five red-eye-off modes.
        0x500c => match raw {
            0x0001 => "Auto".into(),
            0x8001 => "Forced Flash".into(),
            0x8006 => "Slow Synchro".into(),
            0x0002 => "Suppressed Flash".into(),
            0x8008 => "Commander".into(),
            other => format!("0x{other:04x}"),
        },
        // X70 1.10 self-timer codes from its table at 0x013c1714.
        0x5012 => match raw {
            0 => "Off".into(),
            2 => "2 Sec".into(),
            4 => "10 Sec".into(),
            other => other.to_string(),
        },
        0x500e => match raw {
            1 => "M".into(),
            2 => "P".into(),
            3 => "A".into(),
            4 => "S".into(),
            other => other.to_string(),
        },
        0x500a => match raw {
            0x0001 => "MF".into(),
            0x0002 => "AF".into(),
            0x8001 => "AF-S".into(),
            0x8002 => "AF-C".into(),
            other => format!("0x{other:04x}"),
        },
        // Bars out of three: EXR II reports 1 (empty) to 4 (full); XApp
        // bodies report 6 (10 %) to 11 (full).
        0xd242 => match raw {
            1..=4 => format!("{}/3", raw - 1),
            6 => "0/3".into(),
            7..=11 => format!("{}/3", ((raw - 6) * 3).div_ceil(5)),
            other => other.to_string(),
        },
        _ => raw.to_string(),
    }
}

fn step_studio_control(
    controls: &mut [RecordControl],
    code: u16,
    values: &[&str],
    increment: bool,
) {
    let Some(control) = controls.iter_mut().find(|c| c.code == code && c.writable) else {
        return;
    };
    let idx = values.iter().position(|v| *v == control.value).unwrap_or(0);
    let next = if increment {
        (idx + 1).min(values.len().saturating_sub(1))
    } else {
        idx.saturating_sub(1)
    };
    control.value = values[next].to_owned();
}

/// Choose the adjacent allowed value for a writable PTP property descriptor.
/// Returns `None` if the property is read-only or already at the boundary.
pub(crate) fn step_property_value(prop: &Property, increment: bool) -> Option<Value> {
    if !prop.writable {
        return None;
    }
    match &prop.form {
        PropertyForm::Enumeration(options) => {
            if options.is_empty() {
                return None;
            }
            let idx = options.iter().position(|v| v == &prop.current)?;
            let next = if increment {
                idx.checked_add(1)?
            } else {
                idx.checked_sub(1)?
            };
            options.get(next).cloned()
        }
        PropertyForm::Range {
            minimum,
            maximum,
            step,
        } => {
            let next = match (&prop.current, minimum, maximum, step) {
                (Value::U8(c), Value::U8(lo), Value::U8(hi), Value::U8(s)) => {
                    let v = if increment {
                        c.saturating_add(*s).min(*hi)
                    } else {
                        c.saturating_sub(*s).max(*lo)
                    };
                    Value::U8(v)
                }
                (Value::I8(c), Value::I8(lo), Value::I8(hi), Value::I8(s)) => {
                    let v = if increment {
                        c.saturating_add(*s).min(*hi)
                    } else {
                        c.saturating_sub(*s).max(*lo)
                    };
                    Value::I8(v)
                }
                (Value::U16(c), Value::U16(lo), Value::U16(hi), Value::U16(s)) => {
                    let v = if increment {
                        c.saturating_add(*s).min(*hi)
                    } else {
                        c.saturating_sub(*s).max(*lo)
                    };
                    Value::U16(v)
                }
                (Value::I16(c), Value::I16(lo), Value::I16(hi), Value::I16(s)) => {
                    let v = if increment {
                        c.saturating_add(*s).min(*hi)
                    } else {
                        c.saturating_sub(*s).max(*lo)
                    };
                    Value::I16(v)
                }
                (Value::U32(c), Value::U32(lo), Value::U32(hi), Value::U32(s)) => {
                    let v = if increment {
                        c.saturating_add(*s).min(*hi)
                    } else {
                        c.saturating_sub(*s).max(*lo)
                    };
                    Value::U32(v)
                }
                (Value::I32(c), Value::I32(lo), Value::I32(hi), Value::I32(s)) => {
                    let v = if increment {
                        c.saturating_add(*s).min(*hi)
                    } else {
                        c.saturating_sub(*s).max(*lo)
                    };
                    Value::I32(v)
                }
                _ => return None,
            };
            (next != prop.current).then_some(next)
        }
        PropertyForm::Any => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_selection_and_hotspot_stops_sync() {
        let mut r = Recorder::default();
        assert_eq!(r.view().transport, RecordTransport::PersonalHotspot);
        let (eff, stop_sync) = r.update(
            RecordInput::Start,
            None,
            "iPhone".into(),
            Some("X70".into()),
            None,
        );
        assert!(stop_sync);
        assert!(matches!(
            eff,
            Some(RecordEffect::Start {
                transport: RecordTransport::PersonalHotspot,
                ..
            })
        ));
        // Cannot change transport while active.
        r.update(
            RecordInput::SelectTransport(RecordTransport::CameraRemoteAp),
            None,
            "iPhone".into(),
            None,
            None,
        );
        assert_eq!(r.view().transport, RecordTransport::PersonalHotspot);

        r.update(RecordInput::Ended, None, "iPhone".into(), None, None);
        r.update(
            RecordInput::SelectTransport(RecordTransport::CameraRemoteAp),
            None,
            "iPhone".into(),
            None,
            None,
        );
        assert_eq!(r.view().transport, RecordTransport::CameraRemoteAp);
        let (eff, stop_sync) = r.update(
            RecordInput::Start,
            Some(0xc0a8_0002),
            "iPhone".into(),
            None,
            None,
        );
        assert!(!stop_sync);
        assert!(matches!(
            eff,
            Some(RecordEffect::Start {
                transport: RecordTransport::CameraRemoteAp,
                wifi: Some(0xc0a8_0002),
                ..
            })
        ));
    }

    #[test]
    fn focus_point_clamps_to_camera_grid() {
        let mut r = Recorder::studio();
        r.update(
            RecordInput::Command(RecordCommand::Focus { column: 0, row: 99 }),
            None,
            String::new(),
            None,
            None,
        );
        assert_eq!(
            r.view().focus_point,
            Some(FocusPoint {
                column: 1,
                row: DEFAULT_FOCUS_ROWS,
            })
        );
        r.update(
            RecordInput::Command(RecordCommand::UnlockFocus),
            None,
            String::new(),
            None,
            None,
        );
        assert_eq!(r.view().focus_point, None);
    }

    #[test]
    fn control_tracker_formats_exposure_values() {
        let mut tracker = ControlTracker::new();
        tracker.apply_changes(&[
            (0x500d, 40),
            (0x5007, 280),
            (0x5010, (-333i16) as u16 as u32),
            (0x500f, 800),
            (0x5005, 0x0004),
        ]);
        let controls = tracker.snapshot().exposure;
        let pairs: Vec<_> = controls
            .iter()
            .map(|c| (c.label.as_str(), c.value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("Shutter", "1/250"),
                ("Aperture", "f/2.8"),
                ("EV", "-0.3"),
                ("ISO", "800"),
                ("WB", "Daylight"),
            ]
        );
    }

    /// The D212 changes and film/flash/timer descriptors an X70 1.10 reports
    /// at the start of Camera Remote, read from the emulator in REC with the
    /// camera showing P, AF-S, ISO AUTO 3200, suppressed flash and 883 shots.
    #[test]
    fn control_tracker_groups_x70_remote_values() {
        let mut tracker = ControlTracker::new();
        let enumeration = |code, current, values: &[u16]| Property {
            code,
            data_type: fujimod_ptp::DataType::U16,
            writable: true,
            default: Value::U16(current),
            current: Value::U16(current),
            form: PropertyForm::Enumeration(values.iter().map(|&v| Value::U16(v)).collect()),
        };
        tracker.apply_properties(&[
            enumeration(0x5012, 0, &[0, 2, 4]),
            enumeration(0x500c, 2, &[1, 2, 0x8001, 0x8006, 0x8008]),
            enumeration(0xd001, 1, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
        ]);
        tracker.apply_changes(&[
            (0xd21b, 0),
            (0x500c, 2),
            (0x5012, 0),
            (0xd229, 0x373),
            (0xd22a, 0x68f),
            (0x500e, 2),
            (0xd242, 4),
            (0xd018, 2),
            (0xd241, 0xa),
            (0xd02a, 0x8000_0c80),
            (0xd02b, 0xffff_ffff),
            (0xd028, 0),
            (0x5010, 0),
            (0x5005, 2),
            (0xd001, 1),
            (0x500a, 0x8001),
            (0xd17c, 0x0302_0404),
            (0xd209, 0),
        ]);
        let controls = tracker.snapshot();
        let pairs = |list: &[RecordControl]| {
            list.iter()
                .map(|c| (c.label.clone(), c.value.clone(), c.writable))
                .collect::<Vec<_>>()
        };
        let row = |l: &str, v: &str, w| (l.to_owned(), v.to_owned(), w);
        assert_eq!(
            pairs(&controls.exposure),
            [
                row("EV", "0.0", true),
                row("ISO", "Auto 3200", true),
                row("WB", "Auto", true)
            ]
        );
        assert_eq!(
            pairs(&controls.settings),
            [
                row("Film", "PROVIA/STANDARD", true),
                row("Flash", "Suppressed Flash", true),
                row("Timer", "Off", true),
            ]
        );
        assert_eq!(
            pairs(&controls.readouts),
            [
                row("Mode", "P", false),
                row("Focus", "AF-S", false),
                row("Battery", "3/3", false),
                row("Shots", "883", false),
            ]
        );
        let flash: Vec<_> = controls.settings[1]
            .options
            .iter()
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(
            flash,
            [
                "Auto",
                "Suppressed Flash",
                "Forced Flash",
                "Slow Synchro",
                "Commander"
            ]
        );
        assert_eq!(controls.settings[0].options.len(), 11);
        assert_eq!(controls.settings[0].options[10].label, "CLASSIC CHROME");
    }

    #[test]
    fn studio_sets_a_setting_to_an_offered_value() {
        let mut r = Recorder::studio();
        r.update(
            RecordInput::Command(RecordCommand::SetProperty {
                code: 0xd001,
                value: 11,
            }),
            None,
            String::new(),
            None,
            None,
        );
        assert_eq!(r.view().settings[0].value, "CLASSIC CHROME");
    }

    #[test]
    fn step_property_value_handles_enum_range_and_readonly() {
        let iso = Property {
            code: 0x500f,
            data_type: fujimod_ptp::DataType::U32,
            writable: true,
            default: Value::U32(400),
            current: Value::U32(400),
            form: PropertyForm::Enumeration(vec![
                Value::U32(200),
                Value::U32(400),
                Value::U32(800),
            ]),
        };
        assert_eq!(step_property_value(&iso, true), Some(Value::U32(800)));
        assert_eq!(step_property_value(&iso, false), Some(Value::U32(200)));

        let ro = Property {
            writable: false,
            ..iso
        };
        assert_eq!(step_property_value(&ro, true), None);

        let range = Property {
            code: 0x5010,
            data_type: fujimod_ptp::DataType::I16,
            writable: true,
            default: Value::I16(0),
            current: Value::I16(0),
            form: PropertyForm::Range {
                minimum: Value::I16(-1000),
                maximum: Value::I16(1000),
                step: Value::I16(333),
            },
        };
        assert_eq!(step_property_value(&range, true), Some(Value::I16(333)));
        assert_eq!(step_property_value(&range, false), Some(Value::I16(-333)));
    }
}
