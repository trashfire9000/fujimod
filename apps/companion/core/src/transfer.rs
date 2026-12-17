//! Receiver progress and publication journal, independent of app navigation.
use crate::{browse, stage::Publication};
use fujimod_fuji_wireless::{Photo, import::Progress};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_HISTORY_EVENTS: usize = 50;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Delivery {
    pub id: String,
    pub camera: String,
    pub photo: Photo,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub item: Delivery,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shooting: Option<Box<crate::shooting::Shooting>>,
    pub saved: f64,
    pub tagged: bool,
    #[serde(rename = "assetID")]
    pub asset_id: Option<String>,
}

#[derive(Default, Clone)]
pub(crate) struct View {
    pub(crate) phase: Phase,
    pub(crate) camera: String,
    pub(crate) saved: u32,
    pub(crate) total: u32,
    pub(crate) fraction: f64,
    pub(crate) error: String,
    pub(crate) choose: bool,
    pub(crate) gallery: Option<browse::Gallery>,
}

#[derive(Default, Clone, Copy, PartialEq, Debug, Serialize, facet::Facet)]
#[repr(C)]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    Registering,
    Registered,
    Connecting,
    Browsing,
    Importing,
    Complete,
    Failed,
}

pub(crate) enum Event {
    Listen(bool),
    Registered(String),
    Connecting(String),
    Milestone {
        title: String,
        detail: String,
    },
    PhotoStart {
        filename: String,
        size: u32,
        saved: u32,
        total: u32,
    },
    Browse(browse::Event),
    Transfer(Progress),
    Finished(Progress),
    Failed(String),
}

#[derive(Clone, Debug)]
pub(crate) struct HistoryEvent {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) at: Instant,
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Telemetry {
    pub(crate) next_event_id: u64,
    pub(crate) events: VecDeque<HistoryEvent>,
    pub(crate) last_contact: Option<Instant>,
    pub(crate) last_tcp: Option<Instant>,
    pub(crate) active: bool,
    pub(crate) queue_saved: u32,
    pub(crate) queue_total: u32,
    pub(crate) photo_filename: Option<String>,
    pub(crate) photo_bytes: u32,
    pub(crate) photo_size: u32,
    pub(crate) photo_started: Option<Instant>,
    pub(crate) last_sample_at: Option<Instant>,
    pub(crate) last_sample_bytes: u32,
    pub(crate) ema_bps: Option<f64>,
}

impl Telemetry {
    fn push(&mut self, at: Instant, title: impl Into<String>, detail: impl Into<String>) {
        self.next_event_id += 1;
        if self.events.len() == MAX_HISTORY_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(HistoryEvent {
            id: self.next_event_id,
            title: title.into(),
            detail: detail.into(),
            at,
        });
    }

    pub(crate) fn has_recent_contact(&self, now: Instant, window: Duration) -> bool {
        self.last_contact
            .is_some_and(|at| now.saturating_duration_since(at) < window)
    }

    fn observe(&mut self, event: &Event, now: Instant) {
        match event {
            Event::Listen(_) => {
                self.active = false;
            }
            Event::Registered(_) | Event::Browse(_) => {}
            Event::Connecting(camera) => {
                self.last_tcp = Some(now);
                self.last_contact = Some(now);
                self.active = true;
                self.queue_saved = 0;
                self.queue_total = 0;
                self.photo_filename = None;
                self.photo_bytes = 0;
                self.photo_size = 0;
                self.photo_started = None;
                self.last_sample_at = None;
                self.last_sample_bytes = 0;
                self.ema_bps = None;
                self.push(now, "TCP connected", camera.clone());
            }
            Event::Milestone { title, detail } => {
                self.last_contact = Some(now);
                self.push(now, title.clone(), detail.clone());
            }
            Event::PhotoStart {
                filename,
                size,
                saved,
                total,
            } => {
                self.last_contact = Some(now);
                self.active = true;
                self.queue_saved = *saved;
                self.queue_total = *total;
                self.photo_filename = Some(filename.clone());
                self.photo_bytes = 0;
                self.photo_size = *size;
                self.photo_started = Some(now);
                self.last_sample_at = Some(now);
                self.last_sample_bytes = 0;
                self.ema_bps = None;
            }
            Event::Transfer(p) => {
                self.last_contact = Some(now);
                self.active = true;
                let advanced_photo = p.saved > self.queue_saved;
                self.queue_saved = p.saved;
                self.queue_total = p.total;
                if p.size > 0 {
                    if p.bytes < self.photo_bytes || p.size != self.photo_size {
                        self.photo_started = Some(now);
                        self.last_sample_at = Some(now);
                        self.last_sample_bytes = 0;
                        self.ema_bps = None;
                    }
                    self.photo_bytes = p.bytes;
                    self.photo_size = p.size;
                    if !advanced_photo && p.bytes > self.last_sample_bytes {
                        let dt = self
                            .last_sample_at
                            .map(|t| now.saturating_duration_since(t).as_secs_f64())
                            .unwrap_or(0.0);
                        if dt >= 0.2 {
                            let inst = f64::from(p.bytes - self.last_sample_bytes) / dt;
                            self.ema_bps =
                                Some(self.ema_bps.map_or(inst, |prev| prev * 0.65 + inst * 0.35));
                            self.last_sample_at = Some(now);
                            self.last_sample_bytes = p.bytes;
                        } else if self.ema_bps.is_none() {
                            let elapsed = self
                                .photo_started
                                .map(|t| now.saturating_duration_since(t).as_secs_f64())
                                .unwrap_or(0.0);
                            if elapsed >= 0.2 {
                                self.ema_bps = Some(f64::from(p.bytes) / elapsed);
                            }
                        }
                    }
                }
            }
            Event::Finished(p) => {
                self.last_contact = Some(now);
                self.active = false;
                self.queue_saved = p.saved;
                self.queue_total = p.total;
                self.photo_bytes = self.photo_size;
                if p.offered > 0 || p.total > 0 {
                    let detail = if p.total == 0 {
                        "Already saved".into()
                    } else {
                        format!("{} of {} saved", p.saved, p.total.max(p.saved))
                    };
                    self.push(now, "Import complete", detail);
                }
            }
            Event::Failed(error) => {
                self.last_contact = Some(now);
                self.active = false;
                self.push(now, "Transfer failed", error.clone());
            }
        }
    }
}

impl View {
    fn receive(&mut self, event: Event) {
        let model = self;
        match event {
            Event::Listen(register) => {
                *model = View {
                    phase: if register {
                        Phase::Registering
                    } else {
                        Phase::Listening
                    },
                    ..View::default()
                };
            }
            Event::Registered(camera) => {
                model.camera = camera;
                model.phase = Phase::Registered;
            }
            Event::Connecting(camera) => {
                *model = View {
                    choose: model.choose,
                    ..Default::default()
                };
                model.camera = camera;
                model.phase = Phase::Connecting;
            }
            Event::Milestone { .. } => {}
            Event::PhotoStart { saved, total, .. } => {
                model.gallery = None;
                model.phase = Phase::Importing;
                model.saved = saved;
                model.total = total;
            }
            Event::Browse(event) => browse::update(model, event),
            Event::Transfer(p) => {
                model.gallery = None;
                model.phase = Phase::Importing;
                model.total = p.total;
                model.saved = p.saved;
                let part = if p.size == 0 || p.bytes == p.size {
                    0.0
                } else {
                    (f64::from(p.bytes) / f64::from(p.size)).clamp(0.0, 1.0)
                };
                model.fraction =
                    ((f64::from(p.saved) + part) / f64::from(p.total.max(1))).clamp(0.0, 1.0);
            }
            Event::Finished(p) => {
                model.gallery = None;
                model.choose = false;
                model.phase = Phase::Complete;
                model.saved = p.saved;
                model.total = p.total;
                model.fraction = 1.0;
            }
            Event::Failed(error) => {
                model.gallery = None;
                model.choose = false;
                model.phase = Phase::Failed;
                model.error = error;
            }
        }
    }
}

pub struct Interrupted {
    pub token: String,
    pub item: Delivery,
}
#[derive(Default)]
pub struct Archive {
    pub items: Vec<Receipt>,
    pub interrupted: Vec<Interrupted>,
}
#[derive(Default)]
pub struct Transfers {
    pub track: Mutex<std::collections::VecDeque<crate::connection::Fix>>,
    pub journal: Mutex<()>,
    pub archive: Mutex<Archive>,
    status: Mutex<View>,
    telemetry: Mutex<Telemetry>,
}
impl Transfers {
    pub(crate) fn receiver(&self) -> View {
        self.status.lock().unwrap().clone()
    }
    pub(crate) fn telemetry(&self) -> Telemetry {
        self.telemetry.lock().unwrap().clone()
    }
    pub(crate) fn observe(&self, event: Event) {
        self.telemetry
            .lock()
            .unwrap()
            .observe(&event, Instant::now());
        self.status.lock().unwrap().receive(event);
    }
}
#[derive(Serialize, facet::Facet)]
pub struct CaptureFile {
    id: String,
    filename: String,
    capture_date: String,
}
pub type Callback = extern "C" fn(*mut c_void, *const u8, usize, *mut Publication) -> bool;
pub struct Shell<'a> {
    pub context: *mut c_void,
    pub callback: Callback,
    pub core: &'a Transfers,
    pub canceled: &'a AtomicBool,
}
impl Shell<'_> {
    pub fn emit(&self, item: Delivery, out: *mut Publication) -> bool {
        let file = CaptureFile {
            id: item.id,
            filename: item.photo.filename,
            capture_date: item.photo.capture_date,
        };
        let Ok(bytes) = bincode::serialize(&file) else {
            return false;
        };
        (self.callback)(self.context, bytes.as_ptr(), bytes.len(), out)
    }
    pub fn event(&self, event: Event) {
        self.core.observe(event);
        (self.callback)(self.context, std::ptr::null(), 0, std::ptr::null_mut());
    }
    pub fn stopped(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }
}
impl Transfers {
    pub fn record(&self, f: crate::connection::Fix) {
        let mut track = self.track.lock().unwrap();
        if (0.0..=5000.0).contains(&f.accuracy)
            && (-90.0..=90.0).contains(&f.latitude)
            && (-180.0..=180.0).contains(&f.longitude)
            && f.time.is_finite()
            && track.back().is_none_or(|last| f.time - last.time >= 5.)
        {
            if track.len() == 18000 {
                track.pop_front();
            }
            track.push_back(f);
        }
    }
    pub fn closest(&self, time: f64) -> Option<crate::connection::Fix> {
        let delta = |f: &crate::connection::Fix| (f.time - time).abs();
        self.track
            .lock()
            .unwrap()
            .iter()
            .min_by(|a, b| delta(a).total_cmp(&delta(b)))
            .filter(|f| delta(f) <= 300.)
            .cloned()
    }
}
