//! The camera owns the cadence. Only authenticated requests get a response.
use super::{
    Body, Connection, DEADLINE, Detail, Request, Result, Session, authenticate, benchmark,
    diagnostics, frame_kind, live_protocol,
};
use prost::Message;
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, TcpStream},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

// One minute for the final exchange after the longest camera trial.
const LIMIT: Duration = Duration::from_secs(3600 + 60);
const SAMPLE_SECONDS: &[u64] = &[60, 120, 300, 600, 1200, 1800];
const QUEUE: usize = 32;
/// Every camera log record becomes one diagnostics event of this name. They
/// travel on an unbounded channel: none may be dropped, and the camera's
/// ring bounds a connection's total.
const LOG_EVENT: &str = "camera.Log";
type Fields = BTreeMap<String, i64>;
// Contact delivery must survive a full diagnostics queue. Keep only the latest
// verified observation; the monitor checks its owning session before applying it.
type PendingContact = Arc<Mutex<Option<(i64, Option<u32>, bool)>>>;
// The worker's terminal error, shown in connection history with its message.
type Failure = Arc<Mutex<Option<String>>>;

enum Sample {
    Event(&'static str, Fields),
    // A payload after record probes: detail, offered, received, elapsed.
    Benchmark(Detail, u32, u32, Duration),
}

#[derive(Clone, Copy)]
pub(super) struct Receipt {
    instant: Instant,
    pub time_ms: i64,
}
impl Receipt {
    pub fn now() -> Self {
        Self {
            instant: Instant::now(),
            time_ms: crate::delivery::timestamp() as i64,
        }
    }
}

/// Words 0-10, shared by every record kind, in wire order.
const COMMON_WORDS: [&str; 11] = [
    "magic",
    "version",
    "run",
    "trial",
    "kind",
    "requestedOffSeconds",
    "verdict",
    "failedStage",
    "failureCode",
    "wifiStatus",
    "linkState",
];
/// Words 11-31 of a disconnected-idle attempt (kinds 1-4).
const ATTEMPT_WORDS: [&str; 21] = [
    "offMs",
    "stationStartedMs",
    "hotspotSeenMs",
    "leaseMs",
    "tcpMs",
    "authenticatedMs",
    "scans",
    "hotspotScans",
    "bestRssi",
    "channel",
    "leaseAddress",
    "gateway",
    "roundTripMs",
    "adcStart",
    "adcEnd",
    "batteryLevel",
    "batterySamples",
    "workerDispatches",
    "cameraTime",
    "sinceFailureMs",
    "flags",
];
/// Words 11-31 of a transfer speed record (kind 5).
const SPEED_WORDS: [&str; 21] = [
    "cell",
    "round",
    "source",
    "bytes",
    "transferMs",
    "sendCalls",
    "shortSends",
    "writableWaitMs",
    "bestRssi",
    "channel",
    "frameBytes",
    "sendCapacity",
    "lowWater",
    "readBytes",
    "flags",
    "power",
    "driverPriority",
    "cardReads",
    "cardReadMs",
    "cameraTime",
    "longestSendMs",
];
const SPEED_KIND: u32 = 5;
const ATTEMPT_MAGIC: u32 = 0x4253_4d46;
const ATTEMPT_VERSION: u32 = 1;
// Words the camera writes as signed int32 (RSSI is word 19 in every kind).
const SIGNED_WORDS: [usize; 2] = [9, 19];

/// One 128-byte attempt record, validated before it reaches diagnostics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Attempt([u32; 32]);
impl Attempt {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let bytes: &[u8; 128] = bytes.try_into().map_err(|_| {
            format!(
                "Invalid benchmark record length {} (expected 128)",
                bytes.len()
            )
        })?;
        let words: [u32; 32] = std::array::from_fn(|i| {
            u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        if words[0] != ATTEMPT_MAGIC {
            return Err(format!(
                "Invalid benchmark record magic {:#010x} (expected {ATTEMPT_MAGIC:#010x})",
                words[0]
            )
            .into());
        }
        if words[1] != ATTEMPT_VERSION {
            return Err(format!(
                "Unsupported benchmark record version {} (expected {ATTEMPT_VERSION})",
                words[1]
            )
            .into());
        }
        Ok(Self(words))
    }

    fn fields(&self, fields: &mut Fields) {
        let tail = if self.0[4] == SPEED_KIND {
            &SPEED_WORDS
        } else {
            &ATTEMPT_WORDS
        };
        let names = COMMON_WORDS.iter().chain(tail);
        for (index, (name, word)) in names.zip(self.0).enumerate() {
            let value = if SIGNED_WORDS.contains(&index) {
                i64::from(word as i32)
            } else {
                i64::from(word)
            };
            fields.insert((*name).into(), value);
        }
    }

    /// One connection-history line from the decoded diagnostics fields.
    fn history(fields: &Fields) -> String {
        if fields["kind"] == i64::from(SPEED_KIND) {
            return Self::speed_history(fields);
        }
        let kind = match fields["kind"] {
            1 => "baseline".into(),
            2 => "reconnect".into(),
            3 => "recovery".into(),
            4 => "connected probe".into(),
            other => format!("kind {other}"),
        };
        format!(
            "Run {} · trial {} · {kind} · {} s · {}",
            fields["run"],
            fields["trial"],
            fields["requestedOffSeconds"],
            Self::verdict(fields)
        )
    }

    fn verdict(fields: &Fields) -> String {
        let stage = match fields["failedStage"] {
            1 => "station start".into(),
            2 => "scan".into(),
            3 => "join".into(),
            4 => "lease".into(),
            5 => "TCP".into(),
            6 => "hello".into(),
            7 => "authentication".into(),
            8 => "other".into(),
            other => format!("stage {other}"),
        };
        match fields["verdict"] {
            0 => "pass".into(),
            1 => format!(
                "failed at {stage} · code {} · Wi-Fi {} · link {}",
                fields["failureCode"], fields["wifiStatus"], fields["linkState"]
            ),
            2 => "canceled".into(),
            other => format!("verdict {other}"),
        }
    }

    // Camera-clock throughput. MB/s is decimal megabytes per second.
    fn speed_history(fields: &Fields) -> String {
        let source = match fields["source"] {
            1 => "RAM".into(),
            2 => "SD card".into(),
            3 => "SD card read".into(),
            other => format!("source {other}"),
        };
        let (bytes, ms) = (fields["bytes"], fields["transferMs"]);
        let rate = if (1..i64::from(u32::MAX)).contains(&ms) {
            format!("{:.2} MB/s", bytes as f64 / ms as f64 / 1000.)
        } else {
            "no rate".into()
        };
        let mut line = format!(
            "Cell {} · round {} · {source} · {bytes} bytes · {rate} · RSSI {}",
            fields["cell"], fields["round"], fields["bestRssi"]
        );
        if fields["verdict"] != 0 {
            line += &format!(" · {}", Self::verdict(fields));
        }
        line
    }
}

// Decoded only after the exact record bytes pass authentication.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Contact {
    pub seconds: Option<u32>,
    /// `seconds` is a disconnected-idle benchmark deadline.
    pub benchmark: bool,
    attempt: Option<Attempt>,
    log: Vec<LogRecord>,
}

/// Names of the ten words of a camera lib/log record, in wire order.
const LOG_WORDS: [&str; 10] = [
    "sequence",
    "ticks",
    "timerOffset",
    "event",
    "context",
    "subject",
    "argument0",
    "argument1",
    "callback",
    "invocation",
];

/// One 40-byte camera event log record (companion.proto camera_log).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LogRecord([u32; 10]);
impl LogRecord {
    pub fn decode_all(bytes: &[u8]) -> Result<Vec<Self>> {
        if bytes.is_empty() || bytes.len() % 40 != 0 {
            return Err(format!(
                "Invalid camera log length {} (expected whole 40-byte records)",
                bytes.len()
            )
            .into());
        }
        Ok(bytes
            .chunks_exact(40)
            .map(|record| {
                Self(std::array::from_fn(|i| {
                    u32::from_le_bytes(record[i * 4..i * 4 + 4].try_into().unwrap())
                }))
            })
            .collect())
    }

    fn fields(&self, fields: &mut Fields) {
        for (name, word) in LOG_WORDS.iter().zip(self.0) {
            fields.insert((*name).into(), i64::from(word));
        }
    }
}
impl Contact {
    pub fn decode(frame: &live_protocol::Frame) -> Result<Self> {
        if let Some(seconds) = frame.expect_contact_seconds.filter(|&s| s > 3600) {
            return Err(format!("Invalid contact expectation {seconds} s (maximum 3600)").into());
        }
        let attempt = frame
            .benchmark_record
            .as_deref()
            .map(Attempt::decode)
            .transpose()?;
        let log = frame
            .camera_log
            .as_deref()
            .map(LogRecord::decode_all)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            seconds: frame.expect_contact_seconds,
            benchmark: frame.benchmark_expectation == Some(true),
            attempt,
            log,
        })
    }

    fn fields(&self, fields: &mut Fields) {
        fields.insert(
            "expectContactSeconds".into(),
            i64::from(self.seconds.unwrap_or(0)),
        );
        fields.insert("benchmarkExpectation".into(), self.benchmark.into());
    }
}

struct Endpoint {
    socket: TcpStream,
    stopped: AtomicBool,
}

// The listener owns one worker. A weak socket lets EOF release the descriptor
// immediately. Shutdown interrupts a blocked read or write before we join.
pub(super) struct Worker {
    endpoint: Weak<Endpoint>,
    thread: Option<thread::JoinHandle<()>>,
    camera: String,
    connection: u32,
    contact: PendingContact,
    failure: Failure,
    samples: mpsc::Receiver<Sample>,
    logs: mpsc::Receiver<Fields>,
}

impl Worker {
    pub fn start(
        stream: TcpStream,
        session: Session,
        start: Receipt,
        connection: u32,
        camera: String,
        first: Contact,
    ) -> io::Result<Self> {
        let owner = Arc::new(Endpoint {
            socket: stream,
            stopped: AtomicBool::new(false),
        });
        let endpoint = Arc::downgrade(&owner);
        let (tx, samples) = mpsc::sync_channel(QUEUE);
        let (log_tx, logs) = mpsc::channel();
        let contact = Arc::new(Mutex::new(None));
        let pending = contact.clone();
        let failure = Failure::default();
        let terminal = failure.clone();
        let thread = thread::Builder::new()
            .name("idle-probe".into())
            .spawn(move || {
                let outcomes = tx.clone();
                let mut payload = |detail, offered, received, elapsed| {
                    let _ =
                        outcomes.try_send(Sample::Benchmark(detail, offered, received, elapsed));
                };
                let result = run(
                    &owner,
                    session,
                    start,
                    first,
                    LIMIT,
                    |event, mut fields| {
                        if event == "idle.Probe" {
                            *pending.lock().unwrap() = Some((
                                fields["receivedMs"],
                                Some(fields["expectContactSeconds"] as u32),
                                fields["benchmarkExpectation"] != 0,
                            ));
                        }
                        fields.insert("connection".into(), connection.into());
                        if event == LOG_EVENT {
                            let _ = log_tx.send(fields);
                            return;
                        }
                        let _ = tx.try_send(Sample::Event(event, fields));
                    },
                    &mut payload,
                );
                if let Err(error) = result
                    && !owner.stopped.load(Ordering::Acquire)
                {
                    *terminal.lock().unwrap() = Some(error.to_string());
                }
            })?;
        Ok(Self {
            endpoint,
            thread: Some(thread),
            samples,
            camera,
            connection,
            contact,
            failure,
            logs,
        })
    }

    // Keep native callbacks on the listener thread. Limit work per accept
    // even if a peer pipelines requests faster than the shell can render.
    pub fn report(&self, shell: &crate::Shell) {
        let mut monitors = shell.core.monitor();
        let Some(monitor) = monitors.for_camera_mut(&self.camera) else {
            return;
        };
        let mut changed = false;
        if let Some((time_ms, seconds, benchmark)) = self.contact.lock().unwrap().take() {
            monitor.probe_contact(self.connection, time_ms, seconds, benchmark);
            changed = true;
        }
        for sample in self.samples.try_iter().take(QUEUE) {
            match sample {
                Sample::Event(event, fields) => {
                    if event == "benchmark.Attempt" {
                        monitor.history("Benchmark attempt", Attempt::history(&fields));
                    }
                    monitor.record(event, fields);
                }
                Sample::Benchmark(detail, offered, received, elapsed) => {
                    diagnostics::record_benchmark(
                        monitor,
                        self.connection,
                        detail,
                        offered,
                        received,
                        elapsed,
                    );
                }
            }
            changed = true;
        }
        for fields in self.logs.try_iter() {
            monitor.record(LOG_EVENT, fields);
            changed = true;
        }
        // After the queued samples, so the failure follows the last probe.
        if let Some(message) = self.failure.lock().unwrap().take() {
            monitor.failure("Idle probe", &message);
            changed = true;
        }
        drop(monitors);
        if changed {
            shell.refresh();
        }
    }

    pub fn stop(&mut self) {
        if let Some(owner) = self.endpoint.upgrade() {
            owner.stopped.store(true, Ordering::Release);
            let _ = owner.socket.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

// Recompute the remaining budget for every syscall, including partial
// delimiters, payloads and tags. Wake only for passive samples or the limit.
struct Trial<'a> {
    socket: &'a TcpStream,
    start: Instant,
    deadline: Instant,
    samples: &'static [u64],
    local: Option<Ipv4Addr>,
    report: &'a mut dyn FnMut(&'static str, Fields),
}

impl Trial<'_> {
    fn sample_due(&mut self) {
        let elapsed = self.start.elapsed();
        let due = self.samples.partition_point(|&s| s <= elapsed.as_secs());
        if due == 0 {
            return;
        }
        // A suspended phone may miss several targets. Report one actual
        // observation, never backfill network state for times we missed.
        let mut fields = Fields::from([
            ("scheduledSec".into(), self.samples[due - 1] as i64),
            ("missed".into(), (due - 1) as i64),
            ("elapsedUs".into(), elapsed.as_micros() as i64),
            ("observedMs".into(), crate::delivery::timestamp() as i64),
        ]);
        self.samples = &self.samples[due..];
        network(self.local, &mut fields);
        (self.report)("idle.Sample", fields);
    }

    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(remaining)
    }
}
impl Read for Trial<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            self.sample_due();
            let mut timeout = self.remaining()?;
            if let Some(&seconds) = self.samples.first() {
                let until = Duration::from_secs(seconds).saturating_sub(self.start.elapsed());
                if until.is_zero() {
                    continue;
                }
                timeout = timeout.min(until);
            }
            self.socket.set_read_timeout(Some(timeout))?;
            let result = self.socket.read(buf);
            self.sample_due();
            match result {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                other => return other,
            }
        }
    }
}
impl Write for Trial<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket
            .set_write_timeout(Some(self.remaining()?.min(DEADLINE)))?;
        self.socket.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

fn run(
    endpoint: &Endpoint,
    session: Session,
    start: Receipt,
    mut contact: Contact,
    limit: Duration,
    mut report: impl FnMut(&'static str, Fields),
    payload: benchmark::Report,
) -> Result<()> {
    let mut stream = Trial {
        socket: &endpoint.socket,
        start: start.instant,
        deadline: start.instant + limit,
        samples: SAMPLE_SECONDS,
        local: match endpoint.socket.local_addr().map(|a| a.ip().to_canonical()) {
            Ok(IpAddr::V4(ip)) => Some(ip),
            _ => None,
        },
        report: &mut report,
    };
    let mut record = 1u32;
    let mut received = start;
    let mut detail = Detail::Success;
    let result = (|| -> Result<()> {
        loop {
            // Record 1 was verified by authenticate. The transfer reader
            // would treat records 3 and up as unsigned JPEG data.
            let Some(reply) = record.checked_add(1) else {
                detail = Detail::RecordLimit;
                return Err("Idle record limit".into());
            };
            let sent = session.send_control(&mut stream, reply, Some(Body::IdleProbe(true)));
            let mut fields = Fields::from([
                ("record".into(), record.into()),
                ("receivedMs".into(), received.time_ms),
                (
                    "elapsedUs".into(),
                    received.instant.duration_since(start.instant).as_micros() as i64,
                ),
                (
                    "replyUs".into(),
                    received.instant.elapsed().as_micros() as i64,
                ),
                ("sent".into(), sent.is_ok().into()),
            ]);
            contact.fields(&mut fields);
            network(stream.local, &mut fields);
            (stream.report)("idle.Probe", fields);
            if let Some(attempt) = contact.attempt {
                let mut fields = Fields::from([
                    ("record".into(), record.into()),
                    ("receivedMs".into(), received.time_ms),
                ]);
                attempt.fields(&mut fields);
                (stream.report)("benchmark.Attempt", fields);
            }
            for entry in &contact.log {
                let mut fields = Fields::from([
                    ("record".into(), record.into()),
                    ("receivedMs".into(), received.time_ms),
                ]);
                entry.fields(&mut fields);
                (stream.report)(LOG_EVENT, fields);
            }
            sent?;
            record = reply + 1;
            // EOF between records is normal. EOF within one is truncation.
            let mut first = [0];
            if stream.read(&mut first)? == 0 {
                return Ok(());
            }
            let wire = live_protocol::read_frame(&mut first.as_slice().chain(&mut stream))?;
            session.verify(&mut stream, record, &wire)?;
            let (kind, mut value) = frame_kind(&wire)?;
            if kind == 5 {
                // Prost narrows a uint32 varint modulo 2^32. Reject a wider count.
                if prost::encoding::decode_varint(&mut value)? > u64::from(u32::MAX) {
                    detail = Detail::Oversized;
                    return Err(live_protocol::WireError::Oversized.into());
                }
                let Some(Body::BenchmarkBytes(size)) = live_protocol::Frame::decode(wire)?.body
                else {
                    detail = Detail::WrongFrame;
                    return Err("Expected a benchmark payload offer".into());
                };
                if let Some(invalid) = benchmark::size_detail(size) {
                    payload(invalid, size, 0, Duration::ZERO);
                    detail = invalid;
                    return Err(format!("Invalid benchmark payload size {size}").into());
                }
                // The payload ends the connection. Each read gets the transfer deadline.
                let Some(want) = record.checked_add(1) else {
                    detail = Detail::RecordLimit;
                    return Err("Idle record limit".into());
                };
                endpoint.socket.set_read_timeout(Some(DEADLINE))?;
                let mut socket = &endpoint.socket;
                benchmark::receive(&mut socket, &session, want, size, payload, || {
                    endpoint.stopped.load(Ordering::Acquire)
                })?;
                return Ok(());
            }
            let frame = live_protocol::Frame::decode(wire)?;
            if kind != 8 || frame.body != Some(Body::IdleProbe(true)) {
                detail = Detail::WrongFrame;
                return Err("Expected an idle probe".into());
            }
            contact = Contact::decode(&frame).inspect_err(|_| detail = Detail::InvalidMetadata)?;
            received = Receipt::now();
        }
    })();
    if endpoint.stopped.load(Ordering::Acquire) {
        detail = Detail::Stopped;
    } else if let Err(error) = &result
        && detail == Detail::Success
    {
        detail = Detail::classify(error.as_ref());
    }
    let mut fields = Fields::from([
        ("expectedRecord".into(), record.into()),
        (
            "elapsedUs".into(),
            start.instant.elapsed().as_micros() as i64,
        ),
        ("observedMs".into(), crate::delivery::timestamp() as i64),
        ("detail".into(), detail as i64),
    ]);
    network(stream.local, &mut fields);
    (stream.report)("idle.End", fields);
    result
}

// Only address classes and flags leave the process. Absence means unknown.
// Compare the endpoint saved at accept with the current interface list,
// even after shutdown. Never open a socket or trigger network discovery.
fn network(local: Option<Ipv4Addr>, fields: &mut Fields) {
    let Some(ip) = local else { return };
    fields.insert("loopback".into(), ip.is_loopback().into());
    fields.insert("private".into(), ip.is_private().into());
    fields.insert(
        "hotspotGateway".into(),
        (ip == Ipv4Addr::new(172, 20, 10, 1)).into(),
    );
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        let mut head = std::ptr::null_mut();
        // SAFETY: getifaddrs owns this list until freeifaddrs. Only non-null
        // AF_INET addresses are read as sockaddr_in. No references escape.
        unsafe {
            if libc::getifaddrs(&mut head) != 0 {
                return;
            }
            let mut cursor = head;
            fields.insert("addressPresent".into(), 0);
            while let Some(item) = cursor.as_ref() {
                cursor = item.ifa_next;
                let addr = item.ifa_addr;
                if !addr.is_null()
                    && i32::from((*addr).sa_family) == libc::AF_INET
                    && (*addr.cast::<libc::sockaddr_in>())
                        .sin_addr
                        .s_addr
                        .to_ne_bytes()
                        == ip.octets()
                {
                    fields.insert("addressPresent".into(), 1);
                    for (name, flag) in [
                        ("interfaceUp", libc::IFF_UP),
                        ("running", libc::IFF_RUNNING),
                    ] {
                        fields.insert(name.into(), (item.ifa_flags & flag as u32 != 0).into());
                    }
                    break;
                }
            }
            libc::freeifaddrs(head);
        }
    }
}

/// Run one authenticated idle trial on an accepted loopback connection.
pub fn idle_probe_once(
    mut stream: TcpStream,
    key: &[u8; 32],
    report: impl FnMut(&'static str, BTreeMap<String, i64>),
) -> Result<()> {
    if *key == [0; 32] {
        return Err("Invalid transfer pairing".into());
    }
    stream.set_read_timeout(Some(DEADLINE))?;
    stream.set_write_timeout(Some(DEADLINE))?;
    let (session, request) = authenticate(&mut stream, key, Connection::new(None))?;
    let Request::IdleProbe(contact) = request else {
        return Err("Expected an idle probe".into());
    };
    let endpoint = Endpoint {
        socket: stream,
        stopped: AtomicBool::new(false),
    };
    run(
        &endpoint,
        session,
        Receipt::now(),
        contact,
        LIMIT,
        report,
        &mut |_, _, _, _| {},
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Listener, read_offer};
    use super::*;
    use std::net::TcpListener;

    const PROBE: Option<Body> = Some(Body::IdleProbe(true));
    const KEY: [u8; 32] = [7; 32];

    #[test]
    fn first_probe_requires_true_signed_without_advisories() {
        let session = Session::new(&KEY, &[1; 64]);
        for (hello, value, tamper) in [
            (false, true, false),
            (true, true, false),
            (false, false, false),
            (false, true, true),
        ] {
            let mut data = Vec::new();
            if hello {
                live_protocol::send_unknown_advisory(&mut data).unwrap();
            }
            session
                .send_control(&mut data, 1, Some(Body::IdleProbe(value)))
                .unwrap();
            if tamper {
                *data.last_mut().unwrap() ^= 1;
            }
            let result = read_offer(&mut data.as_slice(), &session, Connection::accepted());
            assert_eq!(
                result.ok(),
                (!hello && value && !tamper).then_some(Request::IdleProbe(Contact::default()))
            );
        }
    }

    fn contact_frame(seconds: Option<u32>, record: Option<Vec<u8>>) -> live_protocol::Frame {
        live_protocol::Frame {
            body: PROBE,
            expect_contact_seconds: seconds,
            benchmark_record: record.map(Into::into),
            benchmark_expectation: None,
            camera_log: None,
        }
    }

    #[test]
    fn camera_log_decodes_whole_records_in_order() {
        let bytes: Vec<u8> = (0..20u32).flat_map(u32::to_le_bytes).collect();
        let mut frame = contact_frame(Some(10), None);
        frame.camera_log = Some(bytes.into());
        let contact = Contact::decode(&frame).unwrap();
        assert_eq!(contact.log.len(), 2);
        let mut fields = Fields::new();
        contact.log[1].fields(&mut fields);
        assert_eq!(fields["sequence"], 10);
        assert_eq!(fields["event"], 13);
        assert_eq!(fields["invocation"], 19);
        for length in [0usize, 39, 41] {
            frame.camera_log = Some(vec![0; length].into());
            assert!(Contact::decode(&frame).is_err(), "{length}");
        }
    }

    // Word i holds i, except the header and the two signed words.
    fn attempt_words() -> [u32; 32] {
        let mut words = std::array::from_fn(|i| i as u32);
        words[0] = ATTEMPT_MAGIC;
        words[1] = ATTEMPT_VERSION;
        words[9] = -7i32 as u32;
        words[19] = -61i32 as u32;
        words
    }

    fn attempt_bytes(words: [u32; 32]) -> Vec<u8> {
        words.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    fn attempt_record() -> Vec<u8> {
        attempt_bytes(attempt_words())
    }

    #[test]
    fn attempt_record_decodes_every_word() {
        let attempt = Attempt::decode(&attempt_record()).unwrap();
        let mut fields = Fields::new();
        attempt.fields(&mut fields);
        assert_eq!(fields.len(), 32);
        assert_eq!(fields["magic"], 0x4253_4d46);
        assert_eq!(fields["version"], 1);
        assert_eq!(fields["run"], 2);
        assert_eq!(fields["wifiStatus"], -7);
        assert_eq!(fields["bestRssi"], -61);
        assert_eq!(fields["leaseAddress"], 21);
        assert_eq!(fields["flags"], 31);
        assert_eq!(
            Attempt::history(&fields),
            "Run 2 · trial 3 · connected probe · 5 s · verdict 6"
        );
        let mut words = attempt_words();
        words[16] = u32::MAX; // authentication not reached
        let mut fields = Fields::new();
        Attempt::decode(&attempt_bytes(words))
            .unwrap()
            .fields(&mut fields);
        assert_eq!(fields["authenticatedMs"], i64::from(u32::MAX));
    }

    #[test]
    fn attempt_history_names_failed_stage() {
        let mut words = attempt_words();
        words[4] = 2;
        words[5] = 300;
        words[6] = 1;
        words[7] = 5;
        words[8] = 12;
        words[10] = 0;
        let mut fields = Fields::new();
        Attempt::decode(&attempt_bytes(words))
            .unwrap()
            .fields(&mut fields);
        assert_eq!(
            Attempt::history(&fields),
            "Run 2 · trial 3 · reconnect · 300 s · failed at TCP · code 12 · Wi-Fi -7 · link 0"
        );
    }

    #[test]
    fn attempt_record_rejects_length_magic_and_version() {
        let error = |bytes: &[u8]| Attempt::decode(bytes).unwrap_err().to_string();
        let record = attempt_record();
        assert_eq!(
            error(&record[..127]),
            "Invalid benchmark record length 127 (expected 128)"
        );
        assert_eq!(
            error(&[record.as_slice(), &[0]].concat()),
            "Invalid benchmark record length 129 (expected 128)"
        );
        assert_eq!(
            error(&[]),
            "Invalid benchmark record length 0 (expected 128)"
        );
        let mut words = attempt_words();
        words[0] = 0x4253_4d47;
        assert_eq!(
            error(&attempt_bytes(words)),
            "Invalid benchmark record magic 0x42534d47 (expected 0x42534d46)"
        );
        let mut words = attempt_words();
        words[1] = 2;
        assert_eq!(
            error(&attempt_bytes(words)),
            "Unsupported benchmark record version 2 (expected 1)"
        );
        // The earlier 64-byte idle report has no magic word.
        assert!(error(&[0; 64]).contains("length 64"));
    }

    fn speed_words() -> [u32; 32] {
        let mut words = attempt_words();
        words[4] = 5;
        words[6] = 0;
        words[11] = 7; // cell
        words[12] = 2; // round
        words[13] = 1; // RAM
        words[14] = 8_388_608;
        words[15] = 16_777; // 0.50 MB/s
        words
    }

    #[test]
    fn speed_record_uses_speed_field_names() {
        let mut fields = Fields::new();
        Attempt::decode(&attempt_bytes(speed_words()))
            .unwrap()
            .fields(&mut fields);
        assert_eq!(fields.len(), 32);
        assert_eq!(fields["kind"], 5);
        assert_eq!(fields["linkState"], 10);
        assert_eq!(fields["cell"], 7);
        assert_eq!(fields["round"], 2);
        assert_eq!(fields["source"], 1);
        assert_eq!(fields["bytes"], 8_388_608);
        assert_eq!(fields["transferMs"], 16_777);
        assert_eq!(fields["bestRssi"], -61);
        assert_eq!(fields["longestSendMs"], 31);
        assert!(!fields.contains_key("offMs") && !fields.contains_key("leaseMs"));
        assert_eq!(
            Attempt::history(&fields),
            "Cell 7 · round 2 · RAM · 8388608 bytes · 0.50 MB/s · RSSI -61"
        );
        let mut words = speed_words();
        words[6] = 1;
        words[7] = 5;
        words[8] = 12;
        words[13] = 3;
        words[14] = 0;
        words[15] = u32::MAX;
        let mut fields = Fields::new();
        Attempt::decode(&attempt_bytes(words))
            .unwrap()
            .fields(&mut fields);
        assert_eq!(
            Attempt::history(&fields),
            "Cell 7 · round 2 · SD card read · 0 bytes · no rate · RSSI -61 · \
             failed at TCP · code 12 · Wi-Fi -7 · link 10"
        );
    }

    #[test]
    fn benchmark_expectation_marks_the_deadline() {
        for (flag, seconds, benchmark) in [
            (None, Some(90), false),
            (Some(false), Some(90), false),
            (Some(true), Some(90), true),
            (Some(true), None, true),
        ] {
            let frame = live_protocol::Frame {
                benchmark_expectation: flag,
                ..contact_frame(seconds, None)
            };
            let contact = Contact::decode(&frame).unwrap();
            assert_eq!((contact.seconds, contact.benchmark), (seconds, benchmark));
            let mut fields = Fields::new();
            contact.fields(&mut fields);
            assert_eq!(fields["benchmarkExpectation"], i64::from(benchmark));
        }
    }

    #[test]
    fn first_contact_metadata_requires_authentication_and_valid_bounds() {
        let session = Session::new(&KEY, &[1; 64]);
        let mut wrong_magic = attempt_record();
        wrong_magic[0] ^= 1;
        let mut wrong_version = attempt_record();
        wrong_version[4] = 2;
        for (seconds, record, valid) in [
            (None, None, true),
            (Some(0), Some(attempt_record()), true),
            (Some(1), Some(attempt_record()), true),
            (Some(3600), None, true),
            (Some(3601), None, false),
            (Some(10), Some(attempt_record()[..127].to_vec()), false),
            (Some(10), Some([attempt_record(), vec![0]].concat()), false),
            (Some(10), Some(vec![0; 64]), false),
            (Some(10), Some(wrong_magic.clone()), false),
            (Some(10), Some(wrong_version.clone()), false),
        ] {
            let frame = contact_frame(seconds, record);
            let mut data = vec![];
            session.send_contact(&mut data, 1, frame).unwrap();
            assert_eq!(
                read_offer(&mut data.as_slice(), &session, Connection::accepted()).is_ok(),
                valid
            );
            *data.last_mut().unwrap() ^= 1;
            assert!(read_offer(&mut data.as_slice(), &session, Connection::accepted()).is_err());
        }
    }

    #[test]
    fn subsequent_contact_metadata_and_record_keep_boolean_reply() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut camera = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let endpoint = Endpoint {
            socket: listener.accept().unwrap().0,
            stopped: AtomicBool::new(false),
        };
        let session = Session::new(&KEY, &[1; 64]);
        session
            .send_contact(
                &mut camera,
                3,
                live_protocol::Frame {
                    benchmark_expectation: Some(true),
                    ..contact_frame(Some(3600), Some(attempt_record()))
                },
            )
            .unwrap();
        session
            .send_contact(&mut camera, 5, contact_frame(None, None))
            .unwrap();
        session
            .send_contact(&mut camera, 7, contact_frame(Some(0), None))
            .unwrap();
        // An invalid record must never become a contact or receive a reply.
        session
            .send_contact(&mut camera, 9, contact_frame(Some(1), Some(vec![0; 64])))
            .unwrap();
        camera.shutdown(Shutdown::Write).unwrap();
        let mut log = vec![];
        let error = run(
            &endpoint,
            Session::new(&KEY, &[1; 64]),
            Receipt::now(),
            Contact {
                seconds: Some(10),
                ..Default::default()
            },
            Duration::from_secs(1),
            |event, fields| log.push((event, fields)),
            &mut |_, _, _, _| {},
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Invalid benchmark record length 64 (expected 128)"
        );
        drop(endpoint);
        for record in [2, 4, 6, 8] {
            reply(&mut camera, &session, record);
        }
        assert_eq!(camera.read(&mut [0]).unwrap(), 0);
        let probes: Vec<_> = log
            .iter()
            .filter(|(e, _)| *e == "idle.Probe")
            .map(|(_, f)| f)
            .collect();
        assert_eq!(probes.len(), 4);
        assert_eq!(
            probes
                .iter()
                .map(|f| f["expectContactSeconds"])
                .collect::<Vec<_>>(),
            [10, 3600, 0, 0]
        );
        assert_eq!(
            probes
                .iter()
                .map(|f| f["benchmarkExpectation"])
                .collect::<Vec<_>>(),
            [0, 1, 0, 0]
        );
        assert!(probes.iter().all(|f| f["receivedMs"] > 0));
        let attempts: Vec<_> = log
            .iter()
            .filter(|(e, _)| *e == "benchmark.Attempt")
            .map(|(_, f)| f)
            .collect();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["record"], 3);
        assert_eq!(attempts[0]["receivedMs"], probes[1]["receivedMs"]);
        assert_eq!(attempts[0]["trial"], 3);
        assert_eq!(attempts[0]["bestRssi"], -61);
        let (event, end) = log.last().unwrap();
        assert_eq!(*event, "idle.End");
        assert_eq!(end["detail"], Detail::InvalidMetadata as i64);
    }

    // A record probe, then a payload on the same connection.
    #[test]
    fn payload_follows_record_probe_on_one_connection() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut camera = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        camera
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let endpoint = Endpoint {
            socket: listener.accept().unwrap().0,
            stopped: AtomicBool::new(false),
        };
        let session = Session::new(&KEY, &[1; 64]);
        let first =
            Contact::decode(&contact_frame(Some(0), Some(attempt_bytes(speed_words())))).unwrap();
        session
            .send_control(&mut camera, 3, Some(Body::BenchmarkBytes(100_000)))
            .unwrap();
        camera.write_all(&[0xa5; 100_000]).unwrap();
        let mut log = vec![];
        let mut outcomes = vec![];
        run(
            &endpoint,
            Session::new(&KEY, &[1; 64]),
            Receipt::now(),
            first,
            Duration::from_secs(5),
            |event, fields| log.push((event, fields)),
            &mut |detail, offered, received, elapsed| {
                outcomes.push((detail, offered, received, elapsed))
            },
        )
        .unwrap();
        drop(endpoint);
        reply(&mut camera, &session, 2);
        let want = live_protocol::read_frame(&mut camera).unwrap();
        session.verify(&mut camera, 4, &want).unwrap();
        assert_eq!(
            live_protocol::Frame::decode(want).unwrap().body,
            Some(Body::Decision(1))
        );
        assert_eq!(
            session.read(&mut camera, u32::MAX, |_| {}).unwrap(),
            Some(Body::Decision(3))
        );
        assert_eq!(camera.read(&mut [0]).unwrap(), 0);
        assert_eq!(
            log.iter().map(|x| x.0).collect::<Vec<_>>(),
            ["idle.Probe", "benchmark.Attempt", "idle.End"]
        );
        assert_eq!(log[1].1["cell"], 7);
        assert_eq!(log[2].1["detail"], Detail::Success as i64);
        assert_eq!(
            outcomes.iter().map(|o| (o.0, o.2)).collect::<Vec<_>>(),
            [(Detail::Started, 0), (Detail::Success, 100_000)]
        );
        assert!(outcomes[1].3 > Duration::ZERO);
    }

    #[test]
    fn payload_after_probe_rejects_invalid_size() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut camera = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let endpoint = Endpoint {
            socket: listener.accept().unwrap().0,
            stopped: AtomicBool::new(false),
        };
        let session = Session::new(&KEY, &[1; 64]);
        session
            .send_control(&mut camera, 3, Some(Body::BenchmarkBytes(0)))
            .unwrap();
        let mut log = vec![];
        let mut outcomes = vec![];
        let error = run(
            &endpoint,
            Session::new(&KEY, &[1; 64]),
            Receipt::now(),
            Contact::default(),
            Duration::from_secs(1),
            |event, fields| log.push((event, fields)),
            &mut |detail, offered, received, _| outcomes.push((detail, offered, received)),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Invalid benchmark payload size 0");
        assert_eq!(outcomes, [(Detail::BadLength, 0, 0)]);
        assert_eq!(log.last().unwrap().1["detail"], Detail::BadLength as i64);
    }

    fn reply(camera: &mut TcpStream, session: &Session, record: u32) {
        let wire = live_protocol::read_frame(camera).unwrap();
        assert_eq!(&wire[..], &[0x40, 1]);
        session.verify(camera, record, &wire).unwrap();
    }

    #[test]
    fn schedule_has_no_drift_or_backfilled_observations() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _camera = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let socket = listener.accept().unwrap().0;
        let mut log = Vec::new();
        let mut capture = |_, fields: Fields| log.push((fields["scheduledSec"], fields["missed"]));
        let mut trial = Trial {
            socket: &socket,
            start: Instant::now(),
            deadline: Instant::now() + LIMIT,
            samples: SAMPLE_SECONDS,
            local: None,
            report: &mut capture,
        };
        for offset in [0, 61, 62, 121, 301, 602, 1201, 1801, 2100] {
            trial.start = Instant::now() - Duration::from_secs(offset);
            trial.sample_due();
        }
        trial.samples = SAMPLE_SECONDS;
        trial.sample_due();
        assert_eq!(
            log,
            [
                (60, 0),
                (120, 0),
                (300, 0),
                (600, 0),
                (1200, 0),
                (1800, 0),
                (1800, 5)
            ]
        );
    }

    #[test]
    fn passive_samples_use_real_elapsed_time_and_mapped_local_address() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), 0)).unwrap();
        let mut camera =
            TcpStream::connect((Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port()))
                .unwrap();
        let endpoint = Endpoint {
            socket: listener.accept().unwrap().0,
            stopped: AtomicBool::new(false),
        };
        assert!(endpoint.socket.local_addr().unwrap().is_ipv6());
        let mut log = vec![];
        let session = Session::new(&KEY, &[1; 64]);
        let mut start = Receipt::now();
        start.instant -= Duration::from_millis(59_950);
        // Leave the next tag incomplete across the first scheduled observation.
        let mut data = vec![];
        session.send_control(&mut data, 3, PROBE).unwrap();
        camera.write_all(&data[..data.len() - 1]).unwrap();
        run(
            &endpoint,
            Session::new(&KEY, &[1; 64]),
            start,
            Contact::default(),
            Duration::from_secs(62),
            |event, fields| {
                if event == "idle.Sample" {
                    camera.write_all(&data[data.len() - 1..]).unwrap();
                    camera.shutdown(Shutdown::Write).unwrap();
                }
                log.push((event, fields));
            },
            &mut |_, _, _, _| {},
        )
        .unwrap();
        drop(endpoint);
        reply(&mut camera, &session, 2);
        reply(&mut camera, &session, 4);
        assert_eq!(camera.read(&mut [0]).unwrap(), 0);
        assert_eq!(
            log.iter().map(|x| x.0).collect::<Vec<_>>(),
            ["idle.Probe", "idle.Sample", "idle.Probe", "idle.End"]
        );
        assert_eq!(log[1].1["scheduledSec"], 60);
        assert!(log[1].1["elapsedUs"] >= 60_000_000);
        for (_, fields) in log {
            assert_eq!(fields["loopback"], 1);
            #[cfg(any(target_vendor = "apple", target_os = "linux"))]
            assert_eq!(fields["addressPresent"], 1);
        }
    }

    #[test]
    fn signed_probe_sequence_and_terminal_failures() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let session = || Session::new(&KEY, &[1; 64]);
        for (record, body, expected) in [
            (5, PROBE, Detail::Success),
            (3, PROBE, Detail::BadTag), // replay
            (5, Some(Body::Ready(true)), Detail::WrongFrame),
            (5, Some(Body::IdleProbe(false)), Detail::WrongFrame),
            (5, PROBE, Detail::Eof), // truncated tag
            (5, PROBE, Detail::Timeout),
        ] {
            let mut camera = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            camera
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let endpoint = Endpoint {
                socket: listener.accept().unwrap().0,
                stopped: AtomicBool::new(false),
            };
            session().send_control(&mut camera, 3, PROBE).unwrap();
            let mut data = Vec::new();
            session().send_control(&mut data, record, body).unwrap();
            if matches!(expected, Detail::Eof | Detail::Timeout) {
                data.pop();
            }
            camera.write_all(&data).unwrap();
            if expected != Detail::Timeout {
                camera.shutdown(Shutdown::Write).unwrap();
            }
            let mut log = vec![];
            let result = run(
                &endpoint,
                session(),
                Receipt::now(),
                Contact::default(),
                Duration::from_millis(250),
                |name, fields| log.push((name, fields)),
                &mut |_, _, _, _| {},
            );
            drop(endpoint);
            assert_eq!(result.is_ok(), expected == Detail::Success);
            let (name, end) = log.pop().unwrap();
            assert_eq!(name, "idle.End");
            assert_eq!(end["detail"], expected as i64);
            let replies = if expected == Detail::Success { 3 } else { 2 };
            assert_eq!(log.len(), replies);
            for (i, (event, fields)) in log.iter().enumerate() {
                assert_eq!(*event, "idle.Probe");
                assert_eq!(fields["record"], (i * 2 + 1) as i64);
                assert_eq!(fields["loopback"], 1);
                #[cfg(any(target_vendor = "apple", target_os = "linux"))]
                assert_eq!(fields["interfaceUp"], 1);
                assert!(fields["receivedMs"] > 0 && fields["elapsedUs"] <= end["elapsedUs"]);
                reply(&mut camera, &session(), (i * 2 + 2) as u32);
            }
            assert_eq!(camera.read(&mut [0]).unwrap(), 0);
        }
    }

    // One camera connection: authenticate without a hello, optionally send a
    // record probe, then offer and send a payload and wait for BENCHMARK_DONE.
    fn camera_payload(addr: std::net::SocketAddr, probe: bool, size: u32) {
        let mut camera = TcpStream::connect(addr).unwrap();
        camera
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut salt = [1; 64];
        camera.write_all(&salt[..32]).unwrap();
        camera.read_exact(&mut salt[32..]).unwrap();
        let session = Session::new(&KEY, &salt);
        assert_eq!(session.read(&mut camera, 0, |_| {}).unwrap(), None);
        let mut record = 1;
        if probe {
            session
                .send_contact(
                    &mut camera,
                    1,
                    contact_frame(None, Some(attempt_bytes(speed_words()))),
                )
                .unwrap();
            reply(&mut camera, &session, 2);
            record = 3;
        }
        session
            .send_control(&mut camera, record, Some(Body::BenchmarkBytes(size)))
            .unwrap();
        let want = live_protocol::read_frame(&mut camera).unwrap();
        session.verify(&mut camera, record + 1, &want).unwrap();
        assert_eq!(
            live_protocol::Frame::decode(want).unwrap().body,
            Some(Body::Decision(1))
        );
        camera.write_all(&vec![0xa5; size as usize]).unwrap();
        assert_eq!(
            session.read(&mut camera, u32::MAX, |_| {}).unwrap(),
            Some(Body::Decision(3))
        );
    }

    #[test]
    fn back_to_back_payload_connections_are_each_timed() {
        let folder = std::env::temp_dir().join(format!("speed-cells-{}", std::process::id()));
        let listener = Listener {
            socket: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            camera: "test".into(),
            key: &KEY,
            folder: &folder,
            trace: None,
            probe: Default::default(),
            push: Default::default(),
        };
        let shell = crate::Shell {
            context: std::ptr::null_mut(),
            callback: refresh,
            core: &crate::Transfers::default(),
            canceled: &AtomicBool::new(false),
        };
        let addr = listener.socket.local_addr().unwrap();
        for (probe, size) in [(false, 70_000), (true, 50_000), (false, 30_000)] {
            thread::scope(|scope| {
                let peer = scope.spawn(move || camera_payload(addr, probe, size));
                listener.accept(&shell).unwrap();
                peer.join().unwrap();
            });
        }
        // Collect the probe worker's payload outcome.
        listener.stop_probe(&shell);
        let monitor = shell.core.monitor();
        let done: Vec<_> = monitor
            .signals
            .iter()
            .filter(|d| {
                d.event == "receiver.Benchmark" && d.fields["detail"] == Detail::Success as i64
            })
            .collect();
        assert_eq!(
            done.iter().map(|d| d.fields["bytes"]).collect::<Vec<_>>(),
            [70_000, 50_000, 30_000]
        );
        let connections: std::collections::BTreeSet<_> =
            done.iter().map(|d| d.fields["connection"]).collect();
        assert_eq!(connections.len(), 3);
        assert!(
            done.iter()
                .all(|d| d.fields["elapsedUs"] > 0 && d.fields["observedMs"] > 0)
        );
        assert!(
            monitor
                .signals
                .iter()
                .any(|d| d.event == "benchmark.Attempt"
                    && d.fields["cell"] == 7
                    && connections.contains(&d.fields["connection"]))
        );
        assert!(
            monitor
                .view
                .history
                .iter()
                .any(|entry| entry.title == "Benchmark attempt"
                    && entry.detail.starts_with("Cell 7"))
        );
        assert!(
            !monitor
                .view
                .history
                .iter()
                .any(|entry| entry.title == "Idle probe")
        );
        assert!(!folder.exists());
    }

    extern "C" fn refresh(
        _: *mut std::ffi::c_void,
        _: *const u8,
        _: usize,
        _: *mut crate::Publication,
    ) -> bool {
        true
    }

    #[test]
    fn silent_listener_replaces_only_after_authentication_and_stops_on_drop() {
        let folder = std::env::temp_dir().join(format!("idle-probe-{}", std::process::id()));
        let listener = Listener {
            socket: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            camera: "test".into(),
            key: &KEY,
            folder: &folder,
            trace: None,
            probe: Default::default(),
            push: Default::default(),
        };
        let shell = crate::Shell {
            context: std::ptr::null_mut(),
            callback: refresh,
            core: &crate::Transfers::default(),
            canceled: &AtomicBool::new(false),
        };
        let connect = |valid| {
            let mut camera = TcpStream::connect(listener.socket.local_addr().unwrap()).unwrap();
            camera
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            thread::scope(|scope| {
                let peer = scope.spawn(move || {
                    let mut salt = [1; 64];
                    camera.write_all(&salt[..32]).unwrap();
                    camera.read_exact(&mut salt[32..]).unwrap();
                    let session = Session::new(&KEY, &salt);
                    assert_eq!(session.read(&mut camera, 0, |_| {}).unwrap(), None);
                    session
                        .send_control(&mut camera, if valid { 1 } else { 3 }, PROBE)
                        .unwrap();
                    if valid {
                        reply(&mut camera, &session, 2);
                    } else {
                        assert_eq!(camera.read(&mut [0]).unwrap(), 0);
                    }
                    (camera, session)
                });
                listener.accept(&shell).unwrap();
                peer.join().unwrap()
            })
        };
        let (mut first, session) = connect(true);
        assert!(listener.push.borrow().is_none());
        first
            .set_read_timeout(Some(Duration::from_millis(60)))
            .unwrap();
        assert!(matches!(
            first.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        first
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        connect(false);
        session
            .send_contact(
                &mut first,
                3,
                live_protocol::Frame {
                    benchmark_expectation: Some(true),
                    ..contact_frame(Some(30), Some(attempt_record()))
                },
            )
            .unwrap();
        reply(&mut first, &session, 4);
        let (mut second, _) = connect(true);
        assert_eq!(first.read(&mut [0]).unwrap(), 0);
        drop(listener);
        assert_eq!(second.read(&mut [0]).unwrap(), 0);
        let monitor = shell.core.monitor();
        assert!(
            monitor
                .signals
                .iter()
                .any(|d| d.event == "idle.Probe" && d.fields["record"] == 3)
        );
        assert!(
            monitor
                .signals
                .iter()
                .any(|d| d.event == "idle.End" && d.fields["detail"] == Detail::Stopped as i64)
        );
        assert!(monitor.view.current.is_none() && monitor.view.peer.is_none());
        assert!(monitor.view.last_contact_ms.is_some());
        // The replacement's absent expectation clears the old worker's update.
        assert_eq!(monitor.view.expect_at_ms, None);
        assert!(
            monitor
                .view
                .history
                .iter()
                .any(|entry| entry.title == "Benchmark attempt"
                    && entry.detail == "Run 2 · trial 3 · connected probe · 5 s · verdict 6")
        );
        assert!(
            monitor
                .signals
                .iter()
                .any(|d| d.event == "benchmark.Attempt"
                    && d.fields["record"] == 3
                    && d.fields["flags"] == 31)
        );
        assert!(!monitor.view.benchmark_deadline);
        assert!(!folder.exists());
    }
}
