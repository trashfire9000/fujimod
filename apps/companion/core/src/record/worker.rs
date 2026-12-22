//! Dedicated off-bridge worker for Camera Remote AP and Personal Hotspot live view.
use super::{
    ControlTracker, DEFAULT_FOCUS_COLUMNS, DEFAULT_FOCUS_ROWS, RecordCommand, RecordInput,
    RecordPhase, RecordTransport, raw_value, step_property_value,
};
use fujimod_fuji_wireless::{
    Client, Error, PTP_PORT, Result,
    client::{Access, Purpose},
    connect,
    discovery::{Purpose as DiscoveryPurpose, listener::Listener},
    remote::{EVENT_PORT, ExposureControl, FocusGrid, StepDirection, VIDEO_PORT},
    remote_session::{Connector, Entry, Shooting, Streams},
};
use fujimod_ptp::{PropertyForm, StreamingTransport, Transport};
use futures_lite::{
    future::{block_on, pending},
    io::{AssertAsync, AsyncRead},
};
use std::{
    io,
    net::{Ipv4Addr, Shutdown, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
const MAX_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(6);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

pub(crate) struct Options {
    pub transport: RecordTransport,
    pub wifi: Option<Ipv4Addr>,
    pub destination: String,
    pub camera: Option<String>,
    pub address: Option<String>,
    pub guid: [u8; 16],
}

pub(crate) struct Handle {
    pub stopped: AtomicBool,
    pub send: mpsc::SyncSender<RecordCommand>,
    pub commands: Mutex<mpsc::Receiver<RecordCommand>>,
}

impl Handle {
    pub(crate) fn new() -> Self {
        let (send, commands) = mpsc::sync_channel(32);
        Self {
            stopped: AtomicBool::new(false),
            send,
            commands: Mutex::new(commands),
        }
    }
}

struct PeerSockets {
    camera: Ipv4Addr,
    event_port: u16,
    video_port: u16,
    video_shutdown: Arc<Mutex<Option<TcpStream>>>,
}

impl PeerSockets {
    fn new(camera: Ipv4Addr, event_port: u16, video_port: u16) -> Self {
        Self {
            camera,
            event_port,
            video_port,
            video_shutdown: Arc::new(Mutex::new(None)),
        }
    }

    fn shutdown_video(&self) {
        if let Some(stream) = self.video_shutdown.lock().unwrap().take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn open_tcp(ip: Ipv4Addr, port: u16, timeout: Duration) -> Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&(ip, port).into(), timeout)
        .map_err(|e| Error::Ptp(fujimod_ptp::Error::Transport(e.to_string())))?;
    let _ = stream.set_read_timeout(Some(CAPTURE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECT_TIMEOUT));
    // Leave Nagle enabled: real cameras separate PTP command and data reads.
    Ok(stream)
}

impl Connector for PeerSockets {
    type Stream = AssertAsync<TcpStream>;

    async fn connect(&mut self, port: u16) -> Result<Self::Stream> {
        let actual = match port {
            EVENT_PORT => self.event_port,
            VIDEO_PORT => self.video_port,
            _ => return Err(Error::Protocol("unexpected camera stream port".into())),
        };
        let stream = open_tcp(self.camera, actual, CONNECT_TIMEOUT)?;
        if port == VIDEO_PORT {
            // Video reads are canceled by shutting down the cloned handle on stop.
            let _ = stream.set_read_timeout(None);
            if let Ok(cloned) = stream.try_clone() {
                *self.video_shutdown.lock().unwrap() = Some(cloned);
            }
        }
        Ok(AssertAsync::new(stream))
    }
}

pub(crate) fn run(
    opts: Options,
    handle: &Handle,
    on_frame: &(dyn Fn(&[u8]) + Sync),
    on_state: &(dyn Fn(RecordInput) + Sync),
) {
    let result = match opts.transport {
        RecordTransport::CameraRemoteAp => run_camera_remote_ap(&opts, handle, on_frame, on_state),
        RecordTransport::PersonalHotspot => run_personal_hotspot(&opts, handle, on_frame, on_state),
    };
    if let Err(message) = result
        && !handle.stopped.load(Ordering::Acquire)
    {
        on_state(RecordInput::Failed(message));
    }
    on_state(RecordInput::Ended);
}

fn run_camera_remote_ap(
    opts: &Options,
    handle: &Handle,
    on_frame: &(dyn Fn(&[u8]) + Sync),
    on_state: &(dyn Fn(RecordInput) + Sync),
) -> std::result::Result<(), String> {
    let _guard = crate::camera_remote::SESSION
        .try_lock()
        .map_err(|_| "Camera Remote is busy.".to_owned())?;
    let commands = handle.commands.lock().unwrap();
    let mut link = block_on(crate::camera_remote::open(Purpose::Remote, opts.wifi))?;
    let camera_name = {
        let trimmed = link.camera.name.trim();
        if trimmed.is_empty() {
            opts.camera.clone()
        } else {
            Some(trimmed.to_owned())
        }
    };
    let start = block_on(link.session.start_remote(
        &mut link.sockets,
        Entry::LegacyDirect,
        Access {
            polls: 30,
            interval: Duration::from_millis(200),
        },
        MAX_FRAME_BYTES,
        CONNECT_TIMEOUT,
        pending(),
    ));
    let outcome = match start {
        Ok(()) => {
            if let Some(remote) = link.session.remote() {
                run_live_loop(
                    remote.shooting,
                    remote.streams,
                    camera_name,
                    &handle.stopped,
                    &commands,
                    || {},
                    on_frame,
                    on_state,
                )
            } else {
                Err("Remote session did not open.".into())
            }
        }
        Err(error) => Err(format!("Couldn’t start live view. {error}")),
    };
    let _ = block_on(link.session.close(CLOSE_TIMEOUT));
    outcome
}

fn parse_loopback_bridge(spec: &str) -> Option<(Ipv4Addr, u16, u16, u16)> {
    let (host, ports) = spec.trim().split_once(':')?;
    let ip: Ipv4Addr = host.parse().ok()?;
    if !ip.is_loopback() {
        return None;
    }
    let mut parts = ports.split(',');
    let cmd: u16 = parts.next()?.parse().ok()?;
    let evt: u16 = parts.next()?.parse().ok()?;
    let vid: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((ip, cmd, evt, vid))
}

fn run_personal_hotspot(
    opts: &Options,
    handle: &Handle,
    on_frame: &(dyn Fn(&[u8]) + Sync),
    on_state: &(dyn Fn(RecordInput) + Sync),
) -> std::result::Result<(), String> {
    let commands = handle.commands.lock().unwrap();
    if let Some((ip, cmd_port, evt_port, vid_port)) =
        opts.address.as_deref().and_then(parse_loopback_bridge)
    {
        return run_hotspot_session(
            ip,
            cmd_port,
            evt_port,
            vid_port,
            &opts.destination,
            opts.guid,
            opts.camera.clone(),
            &handle.stopped,
            &commands,
            on_frame,
            on_state,
        );
    }
    let direct = opts
        .address
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::receiver::local_address)
        .transpose()
        .map_err(|e| e.to_string())?;
    let mut listener = Listener::bind(DiscoveryPurpose::Import, &opts.destination)
        .map_err(|e| format!("Couldn’t listen for the camera on Personal Hotspot. {e}"))?;
    let (ip, camera_name) = accept_hotspot_offer(
        &mut listener,
        direct,
        opts.camera.as_deref(),
        &handle.stopped,
    )?;
    if handle.stopped.load(Ordering::Acquire) {
        return Ok(());
    }
    run_hotspot_session(
        ip,
        PTP_PORT,
        EVENT_PORT,
        VIDEO_PORT,
        &opts.destination,
        opts.guid,
        camera_name,
        &handle.stopped,
        &commands,
        on_frame,
        on_state,
    )
}

fn accept_hotspot_offer(
    listener: &mut Listener,
    direct: Option<Ipv4Addr>,
    expected_camera: Option<&str>,
    stopped: &AtomicBool,
) -> std::result::Result<(Ipv4Addr, Option<String>), String> {
    while !stopped.load(Ordering::Acquire) {
        let ip = match listener.try_discover() {
            Ok(Some(offer)) if offer.importer.is_some() => Some(offer.camera),
            Ok(_) => direct,
            Err(error) => return Err(format!("Hotspot discovery failed. {error}")),
        };
        let Some(ip) = ip else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let mut approve =
            |_peer: std::net::SocketAddr, req: &fujimod_fuji_wireless::discovery::Request| {
                let Some(name) = req
                    .camera_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return false;
                };
                expected_camera.is_none_or(|expected| expected.is_empty() || expected == name)
            };
        match listener.contact(ip, Duration::from_secs(30), &mut approve, || {
            stopped.load(Ordering::Acquire)
        }) {
            Ok(req) => return Ok((ip, req.camera_name)),
            Err(e) if e.kind() == io::ErrorKind::TimedOut && direct.is_some() => continue,
            Err(_) if stopped.load(Ordering::Acquire) => return Ok((ip, None)),
            Err(error) => return Err(format!("Camera didn’t answer on Personal Hotspot. {error}")),
        }
    }
    Ok((Ipv4Addr::UNSPECIFIED, None))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_hotspot_session(
    ip: Ipv4Addr,
    command_port: u16,
    event_port: u16,
    video_port: u16,
    destination: &str,
    guid: [u8; 16],
    camera_name: Option<String>,
    stopped: &AtomicBool,
    commands: &mpsc::Receiver<RecordCommand>,
    on_frame: &(dyn Fn(&[u8]) + Sync),
    on_state: &(dyn Fn(RecordInput) + Sync),
) -> std::result::Result<(), String> {
    let tcp = open_tcp(ip, command_port, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
    let client = Client {
        name: destination.to_owned(),
        guid,
    };
    let (session, camera) = block_on(connect(AssertAsync::new(tcp), &client))
        .map_err(|e| format!("Couldn’t connect to camera at {ip}. {e}"))?;
    let name = {
        let trimmed = camera.name.trim();
        if trimmed.is_empty() {
            camera_name
        } else {
            Some(trimmed.to_owned())
        }
    };
    let mut shooting = block_on(Shooting::from_fujimod_auto_save(
        session,
        CONNECT_TIMEOUT,
        pending(),
    ))
    .map_err(|e| format!("Camera didn’t accept hotspot live view. {e}"))?;
    let mut sockets = PeerSockets::new(ip, event_port, video_port);
    let outcome =
        match block_on(shooting.start(&mut sockets, MAX_FRAME_BYTES, CONNECT_TIMEOUT, pending())) {
            Ok(mut streams) => run_live_loop(
                &mut shooting,
                &mut streams,
                name,
                stopped,
                commands,
                || sockets.shutdown_video(),
                on_frame,
                on_state,
            ),
            Err(error) => Err(format!("Couldn’t start hotspot live view. {error}")),
        };
    sockets.shutdown_video();
    let _ = block_on(shooting.stop(CLOSE_TIMEOUT, pending()));
    let _ = block_on(shooting.into_session().close());
    outcome
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_live_loop<T, S>(
    shooting: &mut Shooting<T>,
    streams: &mut Streams<S>,
    camera_name: Option<String>,
    stopped: &AtomicBool,
    commands: &mpsc::Receiver<RecordCommand>,
    shutdown_video: impl Fn() + Sync,
    on_frame: &(dyn Fn(&[u8]) + Sync),
    on_state: &(dyn Fn(RecordInput) + Sync),
) -> std::result::Result<(), String>
where
    T: Transport + StreamingTransport,
    S: AsyncRead + Unpin + Send,
{
    let mut tracker = ControlTracker::new();
    if let Some(capture) = shooting.capture()
        && let Ok(props) = capture.properties()
    {
        tracker.apply_properties(&props);
    }
    tracker.apply_changes(&streams.initial_changes);

    let frame_count = AtomicU64::new(0);
    let video_ended = AtomicBool::new(false);
    let video_error: Mutex<Option<String>> = Mutex::new(None);
    let grid = FocusGrid {
        columns: DEFAULT_FOCUS_COLUMNS,
        rows: DEFAULT_FOCUS_ROWS,
    };

    on_state(RecordInput::StateChanged {
        phase: RecordPhase::Live,
        camera: camera_name.clone(),
        status: "Live".into(),
        controls: tracker.snapshot(),
        frame_count: 0,
        is_recording: false,
    });

    let outcome = std::thread::scope(|scope| {
        let video = &mut streams.video;
        let events = &mut streams.events;
        let frame_count_ref = &frame_count;
        let video_ended_ref = &video_ended;
        let video_error_ref = &video_error;

        let video_thread = scope.spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                match block_on(video.next_frame()) {
                    Ok(frame) => {
                        frame_count_ref.fetch_add(1, Ordering::Relaxed);
                        on_frame(&frame.payload);
                    }
                    Err(error) => {
                        if !stopped.load(Ordering::Acquire) {
                            *video_error_ref.lock().unwrap() = Some(error.to_string());
                        }
                        break;
                    }
                }
            }
            video_ended_ref.store(true, Ordering::Release);
        });

        let mut last_poll = Instant::now();
        let mut last_reported_frames = 0u64;
        let mut fatal: Option<String> = None;

        while !stopped.load(Ordering::Acquire) && !video_ended.load(Ordering::Acquire) {
            match commands.recv_timeout(Duration::from_millis(100)) {
                Ok(cmd) => {
                    let cmd_result = execute_command(shooting, events, grid, &mut tracker, cmd);
                    match cmd_result {
                        Ok(status_note) => {
                            if let Ok(changes) =
                                block_on(shooting.poll_changes(COMMAND_TIMEOUT, pending()))
                            {
                                tracker.apply_changes(&changes);
                            }
                            let is_rec = shooting.is_recording();
                            let phase = if is_rec {
                                RecordPhase::Recording
                            } else {
                                RecordPhase::Live
                            };
                            let frames = frame_count.load(Ordering::Relaxed);
                            last_reported_frames = frames;
                            on_state(RecordInput::StateChanged {
                                phase,
                                camera: camera_name.clone(),
                                status: status_note.unwrap_or_else(|| {
                                    if is_rec { "Recording" } else { "Live" }.into()
                                }),
                                controls: tracker.snapshot(),
                                frame_count: frames,
                                is_recording: is_rec,
                            });
                        }
                        Err(error) => {
                            on_state(RecordInput::Failed(error));
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }

            if last_poll.elapsed() >= POLL_INTERVAL && !stopped.load(Ordering::Acquire) {
                last_poll = Instant::now();
                let mut changed = false;
                if let Ok(changes) = block_on(shooting.poll_changes(COMMAND_TIMEOUT, pending()))
                    && !changes.is_empty()
                {
                    tracker.apply_changes(&changes);
                    changed = true;
                }
                let frames = frame_count.load(Ordering::Relaxed);
                if changed || frames != last_reported_frames {
                    last_reported_frames = frames;
                    let is_rec = shooting.is_recording();
                    on_state(RecordInput::StateChanged {
                        phase: if is_rec {
                            RecordPhase::Recording
                        } else {
                            RecordPhase::Live
                        },
                        camera: camera_name.clone(),
                        status: if is_rec { "Recording" } else { "Live" }.into(),
                        controls: tracker.snapshot(),
                        frame_count: frames,
                        is_recording: is_rec,
                    });
                }
            }
        }

        if let Some(err) = video_error.lock().unwrap().take()
            && !stopped.load(Ordering::Acquire)
        {
            fatal = Some(format!("Live view stream ended. {err}"));
        }

        stopped.store(true, Ordering::Release);
        shutdown_video();
        let _ = video_thread.join();
        fatal
    });

    if let Some(error) = outcome {
        Err(error)
    } else {
        Ok(())
    }
}

fn execute_command<T, S>(
    shooting: &mut Shooting<T>,
    events: &mut fujimod_fuji_wireless::remote::EventStream<S>,
    grid: FocusGrid,
    tracker: &mut ControlTracker,
    cmd: RecordCommand,
) -> std::result::Result<Option<String>, String>
where
    T: Transport + StreamingTransport,
    S: AsyncRead + Unpin,
{
    match cmd {
        RecordCommand::Shutter => {
            let _preview = block_on(shooting.capture_photo(
                events,
                MAX_PREVIEW_BYTES,
                CAPTURE_TIMEOUT,
                pending(),
            ))
            .map_err(|e| format!("Couldn’t take photo. {e}"))?;
            let _ = shooting.take_capture_notifications();
            Ok(Some("Photo captured".into()))
        }
        RecordCommand::ToggleMovie => {
            if shooting.is_recording() {
                block_on(shooting.stop_movie(COMMAND_TIMEOUT, pending()))
                    .map_err(|e| format!("Couldn’t stop recording. {e}"))?;
                Ok(Some("Live".into()))
            } else {
                block_on(shooting.start_movie(COMMAND_TIMEOUT, pending()))
                    .map_err(|e| format!("Couldn’t start recording. {e}"))?;
                Ok(Some("Recording".into()))
            }
        }
        RecordCommand::StepShutter(inc) => {
            block_on(shooting.step(
                ExposureControl::ShutterSpeed,
                if inc {
                    StepDirection::Increment
                } else {
                    StepDirection::Decrement
                },
                COMMAND_TIMEOUT,
                pending(),
            ))
            .map_err(|e| format!("Couldn’t adjust shutter speed. {e}"))?;
            Ok(None)
        }
        RecordCommand::StepAperture(inc) => {
            block_on(shooting.step(
                ExposureControl::Aperture,
                if inc {
                    StepDirection::Increment
                } else {
                    StepDirection::Decrement
                },
                COMMAND_TIMEOUT,
                pending(),
            ))
            .map_err(|e| format!("Couldn’t adjust aperture. {e}"))?;
            Ok(None)
        }
        RecordCommand::StepCompensation(inc) => {
            block_on(shooting.step(
                ExposureControl::Compensation,
                if inc {
                    StepDirection::Increment
                } else {
                    StepDirection::Decrement
                },
                COMMAND_TIMEOUT,
                pending(),
            ))
            .map_err(|e| format!("Couldn’t adjust exposure compensation. {e}"))?;
            Ok(None)
        }
        RecordCommand::StepProperty { code, increment } => {
            let prop = block_on(shooting.property(code, COMMAND_TIMEOUT, pending()))
                .map_err(|e| format!("Couldn’t read camera setting 0x{code:04x}. {e}"))?;
            tracker.apply_property(&prop);
            if let Some(next) = step_property_value(&prop, increment) {
                let updated = block_on(shooting.set(code, &next, COMMAND_TIMEOUT, pending()))
                    .map_err(|e| format!("Couldn’t update camera setting 0x{code:04x}. {e}"))?;
                tracker.apply_value(code, &updated, prop.writable);
            }
            Ok(None)
        }
        RecordCommand::SetProperty { code, value } => {
            let prop = block_on(shooting.property(code, COMMAND_TIMEOUT, pending()))
                .map_err(|e| format!("Couldn’t read camera setting 0x{code:04x}. {e}"))?;
            tracker.apply_property(&prop);
            let target = match &prop.form {
                PropertyForm::Enumeration(options) => options
                    .iter()
                    .find(|v| raw_value(v) == Some(value))
                    .cloned(),
                _ => None,
            }
            .ok_or_else(|| format!("The camera doesn’t offer that value for 0x{code:04x}."))?;
            let updated = block_on(shooting.set(code, &target, COMMAND_TIMEOUT, pending()))
                .map_err(|e| format!("Couldn’t update camera setting 0x{code:04x}. {e}"))?;
            tracker.apply_value(code, &updated, prop.writable);
            Ok(None)
        }
        RecordCommand::Focus { column, row } => {
            block_on(shooting.focus(grid, column, row, COMMAND_TIMEOUT, pending()))
                .map_err(|e| format!("Couldn’t focus. {e}"))?;
            Ok(None)
        }
        RecordCommand::UnlockFocus => {
            block_on(shooting.unlock_focus(COMMAND_TIMEOUT, pending()))
                .map_err(|e| format!("Couldn’t unlock focus. {e}"))?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    fn ptp_packet(kind: u16, code: u16, tx: u32, payload: &[u8]) -> Vec<u8> {
        let len = (12 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&code.to_le_bytes());
        out.extend_from_slice(&tx.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn read_packet(stream: &mut TcpStream) -> (u16, u16, u32, Vec<u8>) {
        let mut head = [0u8; 12];
        stream.read_exact(&mut head).unwrap();
        let len = u32::from_le_bytes(head[0..4].try_into().unwrap()) as usize;
        let kind = u16::from_le_bytes(head[4..6].try_into().unwrap());
        let code = u16::from_le_bytes(head[6..8].try_into().unwrap());
        let tx = u32::from_le_bytes(head[8..12].try_into().unwrap());
        let mut rest = vec![0u8; len - 12];
        stream.read_exact(&mut rest).unwrap();
        (kind, code, tx, rest)
    }

    fn video_frame(jpeg: &[u8]) -> Vec<u8> {
        let total = (18 + jpeg.len()) as u32;
        let mut out = vec![0u8; 18];
        out[..4].copy_from_slice(&total.to_le_bytes());
        out.extend_from_slice(jpeg);
        out
    }

    fn write_greeting_ack(stream: &mut TcpStream) {
        let mut req_len = [0u8; 4];
        stream.read_exact(&mut req_len).unwrap();
        let len = u32::from_le_bytes(req_len) as usize;
        let mut body = vec![0u8; len - 4];
        stream.read_exact(&mut body).unwrap();
        // Greeting ack: 4-byte length + 4-byte kind (2 = ACKNOWLEDGE) + 4-byte conn + 16-byte GUID + UTF-16LE "X70\0"
        let mut name_utf16 = Vec::new();
        for ch in "X70\0".encode_utf16() {
            name_utf16.extend_from_slice(&ch.to_le_bytes());
        }
        let ack_len = (28 + name_utf16.len()) as u32;
        let mut ack = Vec::new();
        ack.extend_from_slice(&ack_len.to_le_bytes());
        ack.extend_from_slice(&2u32.to_le_bytes());
        ack.extend_from_slice(&1u32.to_le_bytes());
        ack.extend_from_slice(&[0x42u8; 16]);
        ack.extend_from_slice(&name_utf16);
        stream.write_all(&ack).unwrap();
    }

    #[test]
    fn hotspot_auto_save_streams_frames_and_handles_commands() {
        let cmd_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ev_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let vid_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let cmd_port = cmd_listener.local_addr().unwrap().port();
        let ev_port = ev_listener.local_addr().unwrap().port();
        let vid_port = vid_listener.local_addr().unwrap().port();

        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_for_frames = stopped.clone();
        let received_frames = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let received_frames_cb = received_frames.clone();
        let states = Arc::new(Mutex::new(Vec::<RecordInput>::new()));
        let states_cb = states.clone();

        let handle = Handle::new();
        let send = handle.send.clone();

        let server = std::thread::spawn(move || {
            let (mut cmd, _) = cmd_listener.accept().unwrap();
            write_greeting_ack(&mut cmd);

            let mut movie_started = false;
            let mut movie_stopped = false;
            let mut stepped = false;
            let mut focused = false;
            let mut offered = false;

            loop {
                let (kind, code, tx, _params) = read_packet(&mut cmd);
                if kind != 1 {
                    continue;
                }
                match code {
                    0x1002 => {
                        // OpenSession
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x1016 => {
                        // SetDevicePropValue (read data packet, then OK)
                        let _ = read_packet(&mut cmd);
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x1014 => {
                        // GetDevicePropDesc
                        cmd.write_all(&ptp_packet(2, code, tx, &[0u8; 4])).unwrap();
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x1015 => {
                        // GetDevicePropValue (DF24 remote version or D212 events)
                        let prop = u32::from_le_bytes(_params[..4].try_into().unwrap());
                        let data: &[u8] = if prop == 0xd212 {
                            if !offered {
                                offered = true;
                                // 1 event: CAMERA_STATE (0xdf00) = 3 (PcAutoSave)
                                &[1, 0, 0x00, 0xdf, 0x03, 0x00, 0, 0]
                            } else {
                                // 1 event: ISO (0x500f) = 400
                                &[1, 0, 0x0f, 0x50, 0x90, 0x01, 0, 0]
                            }
                        } else {
                            &0x200ffu32.to_le_bytes()
                        };
                        cmd.write_all(&ptp_packet(2, code, tx, data)).unwrap();
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x902b => {
                        // GetPropertyDescriptors: 4-byte prefix + 0 properties
                        cmd.write_all(&ptp_packet(2, code, tx, &[0, 0, 0, 0]))
                            .unwrap();
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x101c => {
                        // InitiateOpenCapture
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                        // Spawn event + video acceptors
                        let ev_l = ev_listener.try_clone().unwrap();
                        let vid_l = vid_listener.try_clone().unwrap();
                        std::thread::spawn(move || {
                            let (_ev, _) = ev_l.accept().unwrap();
                            let (mut vid, _) = vid_l.accept().unwrap();
                            for i in 0u8..3 {
                                let jpeg = [0xff, 0xd8, 0x01, i, 0xff, 0xd9];
                                let _ = vid.write_all(&video_frame(&jpeg));
                                std::thread::sleep(Duration::from_millis(15));
                            }
                            std::thread::sleep(Duration::from_secs(2));
                        });
                    }
                    0x902c => {
                        stepped = true;
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x9026 => {
                        focused = true;
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x9020 => {
                        movie_started = true;
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x9021 => {
                        movie_stopped = true;
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x1018 => {
                        // TerminateOpenCapture
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                    0x1003 => {
                        // CloseSession
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                        break;
                    }
                    _ => {
                        cmd.write_all(&ptp_packet(3, 0x2001, tx, &[])).unwrap();
                    }
                }
            }
            (stepped, focused, movie_started, movie_stopped)
        });

        let commands = handle.commands.lock().unwrap();
        let send_commands = send.clone();
        let received_frames_state = received_frames.clone();
        let result = run_hotspot_session(
            Ipv4Addr::LOCALHOST,
            cmd_port,
            ev_port,
            vid_port,
            "iPhone",
            [7u8; 16],
            Some("X70".into()),
            &stopped,
            &commands,
            &move |jpeg| {
                let mut guard = received_frames_cb.lock().unwrap();
                guard.push(jpeg.to_vec());
                if guard.len() == 3 {
                    let _ = send_commands.try_send(RecordCommand::StepShutter(true));
                    let _ = send_commands.try_send(RecordCommand::Focus { column: 5, row: 3 });
                    let _ = send_commands.try_send(RecordCommand::ToggleMovie);
                    let _ = send_commands.try_send(RecordCommand::ToggleMovie);
                }
            },
            &move |input| {
                if let RecordInput::StateChanged {
                    status,
                    is_recording: false,
                    ..
                } = &input
                    && status == "Live"
                    && received_frames_state.lock().unwrap().len() >= 3
                    && states_cb.lock().unwrap().iter().any(|s| {
                        matches!(
                            s,
                            RecordInput::StateChanged {
                                is_recording: true,
                                ..
                            }
                        )
                    })
                {
                    stopped_for_frames.store(true, Ordering::Release);
                }
                states_cb.lock().unwrap().push(input);
            },
        );
        assert!(result.is_ok(), "unexpected error: {result:?}");
        let (stepped, focused, movie_started, movie_stopped) = server.join().unwrap();
        assert!(stepped);
        assert!(focused);
        assert!(movie_started);
        assert!(movie_stopped);
        assert_eq!(received_frames.lock().unwrap().len(), 3);
    }
}
