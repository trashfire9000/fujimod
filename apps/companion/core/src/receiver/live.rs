//! Authenticated plaintext JPEGs (legacy v1 single-photo or persistent v2 multi-photo).
//! Each side contributes fresh randomness once per TCP connection.
//! One HMAC key covers both directions, with monotonically increasing record numbers.
//! Record 0 proves the phone knows the pairing secret before the camera sends metadata.
//! Legacy v1: rec 1 metadata[31], rec 2 decision, rec 3.. chunks, rec u32::MAX receipt.
//! Persistent v2: rec 1.. monotonic across photos: 0x02+qleft[2]+meta[31], decision, chunks, receipt, ... 0x00 end.
//! All integers are big endian. Nagle remains enabled.
#[path = "live_protocol.rs"]
mod live_protocol;
use super::{DEADLINE, Options, Result};
use crate::{Event, Shell, stage::Inbox};
use fujimod_fuji_wireless::{
    Photo,
    import::{Destination, Progress},
};
use fujimod_photo_metadata::CaptureTime;
use futures_lite::future::block_on;
use live_protocol::Session;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    time::{Duration, Instant},
};

const PORT: u16 = 55743;
const CHUNK: usize = 8192;
const WANT: u8 = 1;
const STORED: u8 = 2;
const FRAME_END: u8 = 0x00;
const FRAME_PHOTO_V2: u8 = 0x02;
const INTER_PHOTO_DEADLINE: Duration = Duration::from_secs(30);

pub(super) struct Listener<'a> {
    socket: TcpListener,
    camera: &'a str,
    key: &'a [u8; 32],
    folder: &'a Path,
}

impl<'a> Listener<'a> {
    pub(super) fn bind(opts: &'a Options) -> Result<Option<Self>> {
        let (Some(key), Some(camera)) = (&opts.live_key, opts.camera.as_deref()) else {
            return Ok(None);
        };
        if camera.is_empty() || key == &[0; 32] {
            return Err("Invalid transfer pairing".into());
        }
        let socket = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT))?;
        socket.set_nonblocking(true)?;
        Ok(Some(Self {
            socket,
            camera,
            key,
            folder: &opts.folder,
        }))
    }

    pub(super) fn wait_and_accept(&self, shell: &Shell) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut descriptor = libc::pollfd {
                fd: self.socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one writable descriptor, borrowed from the listener for the call.
            if unsafe { libc::poll(&mut descriptor, 1, 1000) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(());
                }
                return Err(error.into());
            }
        }
        #[cfg(not(unix))]
        std::thread::sleep(Duration::from_millis(250));
        if shell.stopped() {
            return Ok(());
        }
        self.accept(shell)
    }

    // Serial with stock imports. Neither path can replace the other's incoming.part.
    pub(super) fn accept(&self, shell: &Shell) -> Result<()> {
        let (mut stream, _) = match self.socket.accept() {
            Ok(value) => value,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(DEADLINE))?;
        // Unauthenticated probes must not emit UI events or touch staging.
        let Ok(auth) = authenticate(&mut stream, self.key) else {
            return Ok(());
        };
        stream.set_read_timeout(Some(DEADLINE))?;
        shell.event(Event::Connecting(self.camera.into()));
        let mut inbox = Inbox::new(self.folder, shell)?;
        let status = match auth {
            Authenticated::V1 { session, photo } => block_on(receive_v1(
                &mut stream,
                &session,
                self.camera,
                photo,
                &mut inbox,
                shell,
            ))?,
            Authenticated::V2 {
                session,
                next_record,
                photo,
                queue_left,
            } => block_on(receive_v2(
                &mut stream,
                &session,
                self.camera,
                next_record,
                photo,
                queue_left,
                &mut inbox,
                shell,
            ))?,
        };
        shell.event(Event::Finished(status));
        Ok(())
    }
}

enum Authenticated {
    V1 {
        session: Session,
        photo: Photo,
    },
    V2 {
        session: Session,
        next_record: u32,
        photo: Photo,
        queue_left: u16,
    },
}

fn parse_metadata(metadata: &[u8]) -> Result<Photo> {
    if metadata.len() != 31 {
        return Err("Invalid REC file".into());
    }
    let filename = std::str::from_utf8(&metadata[..12])?;
    let capture_date = std::str::from_utf8(&metadata[12..27])?;
    let size = u32::from_be_bytes(metadata[27..].try_into()?);
    if !(4..=64 * 1024 * 1024).contains(&size)
        || !filename.ends_with(".JPG")
        || !metadata[..8]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err("Invalid REC file".into());
    }
    CaptureTime::parse_ptp(capture_date)?;
    Ok(Photo {
        filename: filename.into(),
        capture_date: capture_date.into(),
        size,
    })
}

fn parse_v2_photo_frame(
    session: &Session,
    record: u32,
    lead: u8,
    rest: &[u8; 49],
) -> Result<(Photo, u16)> {
    let mut payload = [0u8; 34];
    payload[0] = lead;
    payload[1..].copy_from_slice(&rest[..33]);
    session.verify_slice(record, &payload, &rest[33..])?;
    let queue_left = u16::from_be_bytes([payload[1], payload[2]]);
    if queue_left == 0 {
        return Err("Invalid queue depth".into());
    }
    let photo = parse_metadata(&payload[3..34])?;
    Ok((photo, queue_left))
}

fn read_byte_or_eof(stream: &mut TcpStream) -> io::Result<Option<u8>> {
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn authenticate(stream: &mut TcpStream, key: &[u8; 32]) -> Result<Authenticated> {
    let mut challenges = [0; 64];
    stream.read_exact(&mut challenges[..32])?;
    getrandom::fill(&mut challenges[32..]).map_err(|_| "No transfer entropy")?;
    let session = Session::new(key, &challenges);
    let mut response = challenges[32..].to_vec();
    session.send(&mut response, 0, &[])?;
    stream.write_all(&response)?;
    let mut lead = [0u8; 1];
    stream.read_exact(&mut lead)?;
    if lead[0] == FRAME_PHOTO_V2 {
        let mut rest = [0u8; 49];
        stream.read_exact(&mut rest)?;
        let (photo, queue_left) = parse_v2_photo_frame(&session, 1, lead[0], &rest)?;
        return Ok(Authenticated::V2 {
            session,
            next_record: 2,
            photo,
            queue_left,
        });
    }
    let mut rest = [0u8; 46];
    stream.read_exact(&mut rest)?;
    let mut metadata = [0u8; 31];
    metadata[0] = lead[0];
    metadata[1..].copy_from_slice(&rest[..30]);
    session.verify_slice(1, &metadata, &rest[30..])?;
    let photo = parse_metadata(&metadata)?;
    Ok(Authenticated::V1 { session, photo })
}

async fn stream_photo(
    stream: &mut TcpStream,
    session: &Session,
    camera: &str,
    photo: &Photo,
    inbox: &mut Inbox<'_>,
    shell: &Shell<'_>,
    status: &mut Progress,
    first_chunk_record: u32,
) -> Result<u32> {
    let started = Instant::now();
    let mut record = first_chunk_record;
    let mut first_bytes_logged = false;
    let mut chunks_in_photo: u32 = 0;

    while status.bytes < photo.size {
        if shell.stopped() {
            return Err("Stopped".into());
        }
        let size = CHUNK.min((photo.size - status.bytes) as usize);
        let bytes = session.read(stream, record, size)?;
        if status.bytes == 0 && !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            return Err("Invalid REC JPEG".into());
        }
        inbox.write(status.bytes, &bytes).await?;
        status.bytes += size as u32;
        chunks_in_photo += 1;
        if !first_bytes_logged && (status.bytes >= 131_072 || status.bytes == photo.size) {
            first_bytes_logged = true;
            shell.event(Event::Milestone {
                title: "First image bytes".into(),
                detail: format!("{} bytes", status.bytes),
            });
        }
        if chunks_in_photo == 1 || chunks_in_photo % 16 == 0 || status.bytes == photo.size {
            shell.event(Event::Transfer(*status));
        }
        record = record.checked_add(1).ok_or("Record overflow")?;
    }

    inbox.complete(camera, photo).await?;
    status.saved += 1;
    let avg_kbps =
        ((f64::from(photo.size) / started.elapsed().as_secs_f64().max(0.001)) / 1024.0).round()
            as u64;
    shell.event(Event::Milestone {
        title: "Saved".into(),
        detail: format!("{} · {} KB/s", photo.filename, avg_kbps),
    });
    shell.event(Event::Transfer(*status));
    Ok(record)
}

async fn receive_v1(
    stream: &mut TcpStream,
    session: &Session,
    camera: &str,
    photo: Photo,
    inbox: &mut Inbox<'_>,
    shell: &Shell<'_>,
) -> Result<Progress> {
    shell.event(Event::Milestone {
        title: "Authenticated".into(),
        detail: photo.filename.clone(),
    });
    let mut status = Progress {
        offered: 1,
        ..Progress::default()
    };
    if shell.stopped() {
        return Err("Stopped".into());
    }
    if inbox.saved(camera, &photo) {
        session.send(stream, 2, &[STORED])?;
        shell.event(Event::Milestone {
            title: "Already saved".into(),
            detail: photo.filename,
        });
        return Ok(status);
    }
    // The next session gets new challenges. Restart incomplete files from zero.
    inbox.resume(camera, &photo).await?;
    status.total = 1;
    status.size = photo.size;
    shell.event(Event::PhotoStart {
        filename: photo.filename.clone(),
        size: photo.size,
        saved: 0,
        total: 1,
    });
    session.send(stream, 2, &[WANT])?;
    let _ = stream_photo(stream, session, camera, &photo, inbox, shell, &mut status, 3).await?;
    // A lost reply is harmless. The next offer gets STORED without a file body.
    let _ = session.send(stream, u32::MAX, &[STORED]);
    Ok(status)
}

#[allow(clippy::too_many_arguments)]
async fn receive_v2(
    stream: &mut TcpStream,
    session: &Session,
    camera: &str,
    mut next_record: u32,
    mut photo: Photo,
    mut queue_left: u16,
    inbox: &mut Inbox<'_>,
    shell: &Shell<'_>,
) -> Result<Progress> {
    shell.event(Event::Milestone {
        title: "Authenticated".into(),
        detail: format!("Persistent session · {queue_left} queued"),
    });
    let mut status = Progress::default();
    loop {
        if shell.stopped() {
            return Err("Stopped".into());
        }
        status.offered += 1;
        status.total = status.saved + u32::from(queue_left);
        status.bytes = 0;
        status.size = photo.size;
        shell.event(Event::Milestone {
            title: "Photo offered".into(),
            detail: format!(
                "{} · {:.1} MB",
                photo.filename,
                f64::from(photo.size) / (1024.0 * 1024.0)
            ),
        });
        if inbox.saved(camera, &photo) {
            session.send(stream, next_record, &[STORED])?;
            next_record = next_record.checked_add(1).ok_or("Record overflow")?;
            status.saved += 1;
            status.bytes = photo.size;
            shell.event(Event::Milestone {
                title: "Already saved".into(),
                detail: photo.filename.clone(),
            });
            shell.event(Event::Transfer(status));
        } else {
            inbox.resume(camera, &photo).await?;
            shell.event(Event::PhotoStart {
                filename: photo.filename.clone(),
                size: photo.size,
                saved: status.saved,
                total: status.total,
            });
            session.send(stream, next_record, &[WANT])?;
            next_record = next_record.checked_add(1).ok_or("Record overflow")?;
            next_record = stream_photo(
                stream,
                session,
                camera,
                &photo,
                inbox,
                shell,
                &mut status,
                next_record,
            )
            .await?;
            session.send(stream, next_record, &[STORED])?;
            next_record = next_record.checked_add(1).ok_or("Record overflow")?;
        }

        if shell.stopped() {
            return Err("Stopped".into());
        }
        stream.set_read_timeout(Some(INTER_PHOTO_DEADLINE))?;
        match read_byte_or_eof(stream)? {
            None => break,
            Some(FRAME_END) => {
                stream.set_read_timeout(Some(DEADLINE))?;
                let mut tag = [0u8; 16];
                stream.read_exact(&mut tag)?;
                session.verify_slice(next_record, &[FRAME_END], &tag)?;
                break;
            }
            Some(FRAME_PHOTO_V2) => {
                stream.set_read_timeout(Some(DEADLINE))?;
                let mut rest = [0u8; 49];
                stream.read_exact(&mut rest)?;
                let (next_photo, next_queue_left) =
                    parse_v2_photo_frame(session, next_record, FRAME_PHOTO_V2, &rest)?;
                next_record = next_record.checked_add(1).ok_or("Record overflow")?;
                photo = next_photo;
                queue_left = next_queue_left;
            }
            Some(_) => return Err("Invalid transfer frame".into()),
        }
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Publication, Transfers, stage};
    use std::{ffi::c_void, fs, sync::atomic::AtomicBool, thread};

    struct Sink {
        allow: bool,
        photos: Vec<Vec<u8>>,
        folder: std::path::PathBuf,
    }
    extern "C" fn publish(
        context: *mut c_void,
        _: *const u8,
        _: usize,
        out: *mut Publication,
    ) -> bool {
        if out.is_null() {
            return true;
        }
        let sink = unsafe { &mut *context.cast::<Sink>() };
        if !sink.allow {
            return false;
        }
        sink.photos
            .push(fs::read(sink.folder.join("incoming.part")).unwrap());
        unsafe { crate::fm_prepare_photo(out, c"asset".as_ptr(), false) }
    }

    #[test]
    fn live_only_requires_an_explicit_pairing() {
        let mut opts = Options {
            folder: ".".into(),
            name: "FUJI".into(),
            camera: Some("X70".into()),
            guid: [0; 16],
            live_key: None,
            live_only: true,
        };
        assert!(opts.live_only);
        assert!(Listener::bind(&opts).unwrap().is_none());
        opts.live_key = Some([0; 32]);
        assert!(Listener::bind(&opts).is_err());
    }

    #[test]
    fn authenticated_retries_and_duplicate_receipt() {
        let folder = std::env::temp_dir().join(format!("rec-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let mut sink = Sink {
            allow: false,
            photos: vec![],
            folder: folder.clone(),
        };
        let listener = Listener {
            socket: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            camera: "X70",
            key: &[7; 32],
            folder: &folder,
        };
        let address = listener.socket.local_addr().unwrap();
        let mut image = vec![0x5a; CHUNK * 2 + 13];
        image[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
        image[CHUNK * 2 + 11..].copy_from_slice(&[0xff, 0xd9]);
        for attempt in 0..6 {
            sink.allow = attempt != 3;
            let shell = Shell {
                context: std::ptr::from_mut(&mut sink).cast(),
                callback: publish,
                core: &Transfers::default(),
                canceled: &AtomicBool::new(false),
            };
            thread::scope(|scope| {
                let data = &image;
                let camera = scope.spawn(move || {
                    let mut stream = TcpStream::connect(address).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(4)))
                        .unwrap();
                    assert!(!stream.nodelay().unwrap());
                    let mut salt = [attempt; 64];
                    stream.write_all(&salt[..32]).unwrap();
                    stream.read_exact(&mut salt[32..]).unwrap();
                    let session =
                        Session::new(if attempt == 0 { &[8; 32] } else { &[7; 32] }, &salt);
                    let proof = session.read(&mut stream, 0, 0);
                    if attempt == 0 {
                        assert!(proof.is_err());
                        return;
                    }
                    proof.unwrap();
                    let mut metadata = b"DSCF0001.JPG20261212T111213".to_vec();
                    metadata.extend((data.len() as u32).to_be_bytes());
                    session.send(&mut stream, 1, &metadata).unwrap();
                    let reply = session.read(&mut stream, 2, 1).unwrap();
                    if attempt == 5 {
                        assert_eq!(reply, [STORED]);
                        return;
                    }
                    assert_eq!(reply, [WANT]);
                    for (index, bytes) in data.chunks(CHUNK).enumerate() {
                        // Truncation, then a replay of a record at the wrong offset.
                        if attempt == 1 && index == 1 {
                            return;
                        }
                        if attempt == 2 && index == 1 {
                            session.send(&mut stream, 3, bytes).unwrap();
                            return;
                        }
                        session.send(&mut stream, index as u32 + 3, bytes).unwrap();
                    }
                    if attempt == 3 {
                        assert!(session.read(&mut stream, u32::MAX, 1).is_err());
                    }
                    // Disconnect without reading the final acknowledgment on attempt 4.
                });
                assert_eq!(listener.accept(&shell).is_err(), (1..=3).contains(&attempt));
                camera.join().unwrap();
            });
            assert_eq!(stage::history(&folder).len(), usize::from(attempt >= 4));
            assert!(!folder.join("incoming.part").exists());
        }
        assert_eq!(sink.photos, [image]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn v2_persistent_session_transfers_multiple_photos_and_duplicates() {
        let folder = std::env::temp_dir().join(format!("rec-v2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir(&folder).unwrap();
        let mut sink = Sink {
            allow: true,
            photos: vec![],
            folder: folder.clone(),
        };
        let listener = Listener {
            socket: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            camera: "X100F",
            key: &[9; 32],
            folder: &folder,
        };
        let address = listener.socket.local_addr().unwrap();
        let mut image1 = vec![0x3c; 140_000];
        image1[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
        image1[139_998..].copy_from_slice(&[0xff, 0xd9]);
        let mut image2 = vec![0x6b; CHUNK + 77];
        image2[..3].copy_from_slice(&[0xff, 0xd8, 0xff]);
        image2[CHUNK + 75..].copy_from_slice(&[0xff, 0xd9]);

        let transfers = Transfers::default();
        let shell = Shell {
            context: std::ptr::from_mut(&mut sink).cast(),
            callback: publish,
            core: &transfers,
            canceled: &AtomicBool::new(false),
        };
        thread::scope(|scope| {
            let d1 = &image1;
            let d2 = &image2;
            let camera = scope.spawn(move || {
                let mut stream = TcpStream::connect(address).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut salt = [0x42u8; 64];
                stream.write_all(&salt[..32]).unwrap();
                stream.read_exact(&mut salt[32..]).unwrap();
                let session = Session::new(&[9; 32], &salt);
                session.read(&mut stream, 0, 0).unwrap();

                let mut next_rec = 1u32;
                let send_meta = |stream: &mut TcpStream,
                                 rec: &mut u32,
                                 name: &[u8; 12],
                                 date: &[u8; 15],
                                 qleft: u16,
                                 size: u32| {
                    let mut m = Vec::with_capacity(34);
                    m.push(FRAME_PHOTO_V2);
                    m.extend_from_slice(&qleft.to_be_bytes());
                    m.extend_from_slice(name);
                    m.extend_from_slice(date);
                    m.extend_from_slice(&size.to_be_bytes());
                    session.send(stream, *rec, &m).unwrap();
                    *rec += 1;
                };

                // Photo 1: new
                send_meta(
                    &mut stream,
                    &mut next_rec,
                    b"DSCF1001.JPG",
                    b"20261216T190001",
                    2,
                    d1.len() as u32,
                );
                assert_eq!(session.read(&mut stream, next_rec, 1).unwrap(), [WANT]);
                next_rec += 1;
                for chunk in d1.chunks(CHUNK) {
                    session.send(&mut stream, next_rec, chunk).unwrap();
                    next_rec += 1;
                }
                assert_eq!(session.read(&mut stream, next_rec, 1).unwrap(), [STORED]);
                next_rec += 1;

                // Photo 2: duplicate of Photo 1 on the SAME TCP connection, while Photo 3 also arrives
                send_meta(
                    &mut stream,
                    &mut next_rec,
                    b"DSCF1001.JPG",
                    b"20261216T190001",
                    2,
                    d1.len() as u32,
                );
                assert_eq!(session.read(&mut stream, next_rec, 1).unwrap(), [STORED]);
                next_rec += 1;

                // Photo 3: new
                send_meta(
                    &mut stream,
                    &mut next_rec,
                    b"DSCF1002.JPG",
                    b"20261216T190002",
                    1,
                    d2.len() as u32,
                );
                assert_eq!(session.read(&mut stream, next_rec, 1).unwrap(), [WANT]);
                next_rec += 1;
                for chunk in d2.chunks(CHUNK) {
                    session.send(&mut stream, next_rec, chunk).unwrap();
                    next_rec += 1;
                }
                assert_eq!(session.read(&mut stream, next_rec, 1).unwrap(), [STORED]);
                next_rec += 1;

                // Clean authenticated end frame
                session.send(&mut stream, next_rec, &[FRAME_END]).unwrap();
            });
            listener.accept(&shell).unwrap();
            camera.join().unwrap();
        });

        assert_eq!(sink.photos, [image1, image2]);
        assert_eq!(transfers.receiver().saved, 3);
        assert_eq!(transfers.receiver().total, 3);
        let events = &transfers.telemetry().events;
        assert!(
            events
                .iter()
                .any(|e| e.title == "First image bytes" && e.detail == "131072 bytes")
        );
        assert!(events.iter().any(|e| e.title == "Import complete"));
        fs::remove_dir_all(folder).unwrap();
    }
}
