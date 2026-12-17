//! Decisions about receiving, independent of worker and OS lifetimes.
use crate::{Phase, Transfers, View, browse::GalleryAction};
use crux_core::capability::Operation;
use facet::Facet;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct Launch {
    pub camera: Option<String>,
    pub paired: Option<String>,
    pub resume: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct Fix {
    pub time: f64,
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum Connect {
    Launch(Launch),
    Start,
    Stop,
    Register,
    Pair,
    ShowCode,
    SavePairing,
    CancelPairing,
    Forget,
    Code(i32),
    Paired(String),
    Forgotten,
    Refresh,
    Ended,
    Failure(String),
    LocationPermission(bool),
    Geotag,
    Sample(Fix),
    Browse(GalleryAction),
    Retry(String),
    Check,
    Expired(u64),
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct Receive {
    pub camera: Option<String>,
    pub paired: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
#[repr(C)]
pub enum Device {
    Receive(Receive),
    Stop,
    Restore(Option<String>),
    Check,
    Remember(String),
    Resume(bool),
    Code,
    SaveKey,
    Forget,
    Clear,
    RequestLocation,
    Track(bool),
    BeginTransfer(u64),
    EndTransfer(u64),
    Gallery(GalleryAction),
}
impl Operation for Device {
    type Output = ();
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct Access {
    pub attempt: u64,
}
impl Operation for Access {
    type Output = Grant;
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct Grant {
    pub allowed: bool,
}
#[derive(Default, PartialEq, Eq)]
enum Run {
    #[default]
    Idle,
    Permission,
    Running,
    Stopping,
}
#[derive(Serialize, Facet)]
pub struct ImageRow {
    key: String,
    filename: String,
    handle: u32,
    selected: bool,
    saved: bool,
    preview: bool,
}
#[derive(Serialize, Facet)]
pub struct ImportRow {
    key: String,
    filename: String,
    camera: String,
    capture_date: String,
    tagged: bool,
    asset: Option<String>,
    metadata: Vec<String>,
}
#[derive(Serialize, Facet)]
pub struct Recovery {
    token: String,
    filename: String,
}
#[derive(Serialize, Facet)]
pub struct ConnectionEvent {
    id: u64,
    title: String,
    detail: String,
    ago: String,
}
#[derive(Serialize, Facet)]
pub struct CameraControl {
    title: String,
    event: Connect,
    destructive: bool,
}
#[derive(Serialize, Facet)]
pub struct ConnectionScreen {
    camera: Option<String>,
    paired: bool,
    pairing: bool,
    code: bool,
    progress: f64,
    queue_label: Option<String>,
    queue_progress: f64,
    photo_label: Option<String>,
    photo_progress: f64,
    speed_label: Option<String>,
    eta_label: Option<String>,
    current_filename: Option<String>,
    last_contact: Option<String>,
    last_tcp: Option<String>,
    connection_events: Vec<ConnectionEvent>,
    primary: String,
    action: Connect,
    enabled: bool,
    can_setup: bool,
    display_name: String,
    illustration: Option<String>,
    setup: Vec<CameraControl>,
    status: String,
    issue: Option<String>,
    tracking: bool,
    choose: bool,
    can_choose: bool,
    gallery: Vec<ImageRow>,
    selected: u32,
    previous: bool,
    next: bool,
    history: Vec<ImportRow>,
    more_history: bool,
    recovery: Vec<Recovery>,
}
#[derive(Default)]
pub struct Connection {
    run: Run,
    attempt: u64,
    background: Option<u64>,
    generation: u64,
    paired: Option<String>,
    stock: Option<String>,
    pairing: bool,
    code: bool,
    location: bool,
    tracking: bool,
    issue: Option<String>,
    status: View,
    launched: bool,
}
impl Connection {
    pub fn camera(&self) -> Option<String> {
        self.paired.clone().or_else(|| self.stock.clone())
    }
    pub fn ticking(&self, service: &Transfers, on_camera_tab: bool) -> bool {
        if self.run == Run::Running
            && matches!(self.status.phase, Phase::Connecting | Phase::Importing)
        {
            return true;
        }
        on_camera_tab
            && service
                .telemetry()
                .has_recent_contact(Instant::now(), Duration::from_secs(3600))
    }
    fn idle(&self) -> bool {
        self.run == Run::Idle && !self.pairing
    }
    pub fn grant(&mut self, id: u64, allowed: bool) -> Vec<Device> {
        if self.run != Run::Permission || self.attempt != id {
            return vec![];
        }
        if !allowed {
            self.run = Run::Idle;
            self.issue = Some("Allow access to add photos in Settings.".into());
            return vec![];
        }
        self.run = Run::Running;
        vec![
            Device::Resume(true),
            Device::Receive(Receive {
                camera: self.camera(),
                paired: self.paired.is_some(),
            }),
        ]
    }
    pub fn update(&mut self, event: Connect, service: &Transfers) -> (Vec<Device>, Option<Access>) {
        use Connect::*;
        let mut tasks = vec![];
        match event {
            Launch(l) if !self.launched => {
                self.launched = true;
                self.stock = l.camera.filter(|v| !v.trim().is_empty());
                self.paired = l.paired;
                tasks.push(Device::Restore(None));
                if l.resume && self.camera().is_some() {
                    let (more, auth) = self.update(Start, service);
                    tasks.extend(more);
                    return (tasks, auth);
                }
            }
            Start if self.idle() && self.camera().is_some() => {
                self.issue = None;
                self.attempt += 1;
                self.run = Run::Permission;
                return (
                    tasks,
                    Some(Access {
                        attempt: self.attempt,
                    }),
                );
            }
            Register if self.idle() && self.paired.is_none() => {
                self.issue = None;
                self.run = Run::Running;
                tasks.push(Device::Receive(Receive {
                    camera: None,
                    paired: false,
                }));
            }
            Stop if self.run == Run::Permission || self.run == Run::Running => {
                tasks.push(Device::Resume(false));
                if self.run == Run::Running {
                    self.run = Run::Stopping;
                    tasks.push(Device::Stop)
                } else {
                    self.run = Run::Idle
                }
            }
            Pair if self.idle() && self.paired.is_none() => {
                self.pairing = true;
                self.issue = None
            }
            ShowCode if self.pairing => tasks.push(Device::Code),
            Code(n) if self.pairing => {
                self.code = n == 0;
                self.issue = match n {
                    0 => None,
                    -2 => Some("Check the hotspot password.".into()),
                    _ => Some("Check the hotspot name and password.".into()),
                }
            }
            SavePairing if self.code => tasks.push(Device::SaveKey),
            Paired(id) if self.code => {
                self.paired = Some(id);
                self.pairing = false;
                self.code = false;
                let (mut more, auth) = self.update(Start, service);
                tasks.push(Device::Clear);
                tasks.append(&mut more);
                return (tasks, auth);
            }
            CancelPairing => {
                self.pairing = false;
                self.code = false;
                self.issue = None;
                tasks.push(Device::Clear)
            }
            Forget if self.idle() && self.paired.is_some() => tasks.push(Device::Forget),
            Forgotten => {
                self.paired = None;
                tasks.push(Device::Resume(false))
            }
            Failure(s) => self.issue = Some(s),
            Refresh | Ended => {
                self.status = service.receiver();
                if self.status.phase == Phase::Registered && self.run == Run::Running {
                    self.stock = Some(self.status.camera.clone());
                    tasks.push(Device::Remember(self.status.camera.clone()));
                }
                if matches!(event, Ended) {
                    let registered =
                        self.status.phase == Phase::Registered && self.run == Run::Running;
                    self.run = Run::Idle;
                    if registered {
                        let (mut more, auth) = self.update(Start, service);
                        tasks.append(&mut more);
                        return (tasks, auth);
                    }
                }
            }
            Expired(id) if self.background == Some(id) => {
                self.issue = Some("Background time expired".into());
                self.run = Run::Stopping;
                tasks.push(Device::Stop);
            }
            Geotag => {
                self.location = !self.location;
                if self.location {
                    tasks.push(Device::RequestLocation)
                } else {
                    self.tracking = false;
                    service.track.lock().unwrap().clear();
                    tasks.push(Device::Track(false))
                }
            }
            LocationPermission(granted) if self.location => {
                self.location = granted;
                self.tracking = granted;
                if !granted {
                    self.issue = Some("Location access denied".into());
                    service.track.lock().unwrap().clear()
                }
                tasks.push(Device::Track(granted))
            }
            Sample(f) if self.tracking => service.record(f),
            Browse(a) if self.run == Run::Running => tasks.push(Device::Gallery(a)),
            Check => tasks.push(Device::Check),
            Retry(token)
                if service
                    .archive
                    .lock()
                    .unwrap()
                    .interrupted
                    .iter()
                    .any(|r| r.token == token) =>
            {
                tasks.push(Device::Restore(Some(token)))
            }
            _ => {}
        }
        let busy = self.run == Run::Running
            && matches!(self.status.phase, Phase::Connecting | Phase::Importing);
        match (busy, self.background) {
            (true, None) => {
                self.generation += 1;
                self.background = Some(self.generation);
                tasks.push(Device::BeginTransfer(self.generation))
            }
            (false, Some(id)) => {
                self.background = None;
                tasks.push(Device::EndTransfer(id))
            }
            _ => {}
        }
        (tasks, None)
    }
    pub fn view(&self, service: &Transfers, history_page: Option<usize>) -> ConnectionScreen {
        let s = &self.status;
        let active = self.run != Run::Idle;
        let (primary, action) = if active {
            ("Stop", Connect::Stop)
        } else if self.camera().is_some() {
            ("Start Receiving", Connect::Start)
        } else {
            ("Register Camera", Connect::Register)
        };
        let g = s.gallery.as_ref().filter(|_| active);
        let mut history = vec![];
        let archive = service.archive.lock().unwrap();
        if let Some(page) = history_page {
            for r in archive.items.iter().rev().skip(page * 48).take(48) {
                let mut metadata = vec![];
                if let Some(s) = r.shooting.as_ref() {
                    metadata.extend(s.lens.clone());
                    metadata.extend(s.film.clone());
                    if let Some([w, h]) = s.dimensions {
                        metadata.push(format!("{w} × {h}"))
                    }
                    metadata.extend(
                        s.exposure()
                            .into_iter()
                            .map(|v| format!("{}  {}", v.title, v.value)),
                    );
                }
                history.push(ImportRow {
                    key: r.item.id.clone(),
                    filename: r.item.photo.filename.clone(),
                    camera: if r.item.camera.len() == 32
                        && r.item.camera.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        r.model.clone().unwrap_or_else(|| "FujiMod".into())
                    } else {
                        r.item.camera.clone()
                    },
                    capture_date: r.item.photo.capture_date.clone(),
                    tagged: r.tagged,
                    asset: r.asset_id.clone(),
                    metadata,
                })
            }
        }
        let status = match self.run {
            Run::Stopping => "Stopping",
            Run::Permission => "Waiting for Photos access",
            Run::Idle => "Idle",
            Run::Running => match s.phase {
                Phase::Listening => "Listening",
                Phase::Registering => "Registering",
                Phase::Registered => "Registered",
                Phase::Connecting => "Connecting",
                Phase::Browsing => "Choosing photos",
                Phase::Importing => "Importing",
                Phase::Complete => "Import complete",
                Phase::Failed => "Transfer failed",
                _ => "Starting",
            },
        };
        let camera = self.camera();
        let model = archive
            .items
            .iter()
            .rev()
            .filter(|r| Some(&r.item.camera) == camera.as_ref())
            .find_map(|r| r.model.clone());
        let illustration = model
            .clone()
            .filter(|name| matches!(name.as_str(), "X70" | "X100T" | "X100F"));
        let display_name = model.unwrap_or_else(|| {
            if self.paired.is_some() {
                "FujiMod".into()
            } else {
                self.stock.clone().unwrap_or_else(|| "Add a camera".into())
            }
        });
        let mut setup = Vec::new();
        if self.paired.is_some() {
            setup.push(CameraControl {
                title: "Forget Camera".into(),
                event: Connect::Forget,
                destructive: true,
            });
        } else {
            setup.push(CameraControl {
                title: "Pair with QR Code".into(),
                event: Connect::Pair,
                destructive: false,
            });
            if self.stock.is_some() {
                setup.push(CameraControl {
                    title: "Register Another Camera".into(),
                    event: Connect::Register,
                    destructive: false,
                });
            }
        }
        let now = Instant::now();
        let telemetry = service.telemetry();
        let transferring = self.run == Run::Running
            && matches!(self.status.phase, Phase::Connecting | Phase::Importing);
        let completed_batch = self.run == Run::Running && self.status.phase == Phase::Complete;
        let mut queue_label = None;
        let mut queue_progress = 0.0;
        let mut photo_label = None;
        let mut photo_progress = 0.0;
        let mut speed_label = None;
        let mut eta_label = None;
        let mut current_filename = None;
        if (transferring || completed_batch) && telemetry.queue_total > 0 {
            let total = telemetry.queue_total.max(telemetry.queue_saved);
            let left = total.saturating_sub(telemetry.queue_saved);
            queue_label = Some(format!(
                "{} of {} saved · {} left",
                telemetry.queue_saved, total, left
            ));
            if completed_batch {
                queue_progress = 1.0;
            } else {
                photo_progress = if telemetry.photo_size > 0 {
                    (f64::from(telemetry.photo_bytes) / f64::from(telemetry.photo_size))
                        .clamp(0.0, 1.0)
                } else {
                    0.0
                };
                queue_progress = ((f64::from(telemetry.queue_saved) + photo_progress)
                    / f64::from(total.max(1)))
                .clamp(0.0, 1.0);
                if telemetry.photo_size > 0 && self.status.phase == Phase::Importing {
                    let pct = (photo_progress * 100.0).round() as u32;
                    photo_label = Some(format!("{pct}%"));
                    current_filename = telemetry.photo_filename.clone();
                    if let Some(bps) = telemetry.ema_bps.filter(|v| v.is_finite() && *v > 1.0) {
                        speed_label = Some(format_speed(bps));
                        eta_label = Some(format_eta(
                            telemetry.photo_size.saturating_sub(telemetry.photo_bytes),
                            bps,
                        ));
                    }
                }
            }
        }
        let last_contact = telemetry.last_contact.map(|at| format_ago(now, at));
        let last_tcp = telemetry
            .last_tcp
            .map(|at| format!("Last TCP connection · {}", format_ago(now, at)));
        let connection_events = telemetry
            .events
            .iter()
            .rev()
            .map(|entry| ConnectionEvent {
                id: entry.id,
                title: entry.title.clone(),
                detail: entry.detail.clone(),
                ago: format_ago(now, entry.at),
            })
            .collect();
        ConnectionScreen {
            setup,
            display_name,
            illustration,
            status: status.into(),
            primary: primary.into(),
            action,
            enabled: self.run != Run::Stopping,
            can_setup: self.idle(),
            camera: self.camera(),
            paired: self.paired.is_some(),
            pairing: self.pairing,
            code: self.code,
            issue: self
                .issue
                .clone()
                .or_else(|| (!s.error.is_empty()).then(|| s.error.clone())),
            tracking: self.location,
            progress: if active { s.fraction } else { 0. },
            queue_label,
            queue_progress,
            photo_label,
            photo_progress,
            speed_label,
            eta_label,
            current_filename,
            last_contact,
            last_tcp,
            connection_events,
            choose: s.choose,
            can_choose: self.run == Run::Running
                && self.paired.is_none()
                && matches!(s.phase, Phase::Listening | Phase::Complete),
            gallery: g
                .map(|g| {
                    g.items
                        .iter()
                        .map(|i| ImageRow {
                            key: i.id.clone(),
                            filename: i.photo.filename.clone(),
                            handle: i.handle,
                            selected: g.selected.contains_key(&i.handle),
                            saved: i.saved,
                            preview: i.preview,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            selected: g.map_or(0, |g| g.selected.len() as u32),
            previous: g.is_some_and(|g| g.page > 0),
            next: g.is_some_and(|g| g.page + 1 < g.pages),
            history,
            more_history: history_page.is_some_and(|p| archive.items.len() > (p + 1) * 48),
            recovery: archive
                .interrupted
                .iter()
                .map(|r| Recovery {
                    token: r.token.clone(),
                    filename: r.item.photo.filename.clone(),
                })
                .collect(),
        }
    }
}

fn format_ago(now: Instant, then: Instant) -> String {
    let secs = now.saturating_duration_since(then).as_secs();
    if secs < 5 {
        "Just now".into()
    } else if secs < 60 {
        format!("{secs} sec. ago")
    } else if secs < 3600 {
        format!("{} min. ago", secs / 60)
    } else {
        format!("{} hr. ago", secs / 3600)
    }
}

fn format_speed(bps: f64) -> String {
    let kbps = (bps / 1024.0).round() as u64;
    if kbps >= 1024 {
        format!("{:.1} MB/s", bps / (1024.0 * 1024.0))
    } else {
        format!("{kbps} KB/s")
    }
}

fn format_eta(remaining: u32, bps: f64) -> String {
    if remaining == 0 {
        return "Saving…".into();
    }
    let secs = (f64::from(remaining) / bps).ceil().max(1.0) as u64;
    if secs < 60 {
        format!("{secs} sec remaining")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins} min remaining")
        } else {
            format!("{mins} min {rem} sec remaining")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::Event as TransferEvent;
    use fujimod_fuji_wireless::import::Progress;

    #[test]
    fn telemetry_formatters_match_expected_labels() {
        let now = Instant::now();
        assert_eq!(format_ago(now, now), "Just now");
        assert_eq!(format_ago(now + Duration::from_secs(23), now), "23 sec. ago");
        assert_eq!(format_ago(now + Duration::from_secs(125), now), "2 min. ago");
        assert_eq!(format_ago(now + Duration::from_secs(7200), now), "2 hr. ago");

        assert_eq!(format_speed(378.0 * 1024.0), "378 KB/s");
        assert_eq!(format_speed(1.5 * 1024.0 * 1024.0), "1.5 MB/s");

        assert_eq!(format_eta(0, 100_000.0), "Saving…");
        assert_eq!(format_eta(500_000, 100_000.0), "5 sec remaining");
        assert_eq!(format_eta(7_500_000, 100_000.0), "1 min 15 sec remaining");
    }

    #[test]
    fn view_exposes_queue_progress_and_connection_history() {
        let service = Transfers::default();
        let mut conn = Connection::default();
        let _ = conn.update(
            Connect::Launch(Launch {
                camera: None,
                paired: Some("scope".into()),
                resume: false,
            }),
            &service,
        );
        let req = conn.update(Connect::Start, &service).1.unwrap();
        let _ = conn.grant(req.attempt, true);

        service.observe(TransferEvent::Connecting("scope".into()));
        service.observe(TransferEvent::Milestone {
            title: "Authenticated".into(),
            detail: "Persistent session · 2 queued".into(),
        });
        service.observe(TransferEvent::PhotoStart {
            filename: "DSCF0001.JPG".into(),
            size: 10_000_000,
            saved: 0,
            total: 2,
        });
        service.observe(TransferEvent::Milestone {
            title: "First image bytes".into(),
            detail: "131072 bytes".into(),
        });
        service.observe(TransferEvent::Transfer(Progress {
            offered: 1,
            total: 2,
            saved: 0,
            bytes: 8_000_000,
            size: 10_000_000,
        }));
        let _ = conn.update(Connect::Refresh, &service);
        let view = conn.view(&service, None);

        assert_eq!(view.queue_label.as_deref(), Some("0 of 2 saved · 2 left"));
        assert_eq!(view.photo_label.as_deref(), Some("80%"));
        assert!((view.photo_progress - 0.8).abs() < 1e-6);
        assert!((view.queue_progress - 0.4).abs() < 1e-6);
        assert_eq!(view.last_contact.as_deref(), Some("Just now"));
        assert!(
            view.last_tcp
                .as_deref()
                .is_some_and(|s| s.starts_with("Last TCP connection ·"))
        );
        assert_eq!(view.connection_events[0].title, "First image bytes");
        assert_eq!(view.connection_events[0].detail, "131072 bytes");
        assert!(conn.ticking(&service, true));
    }
}
