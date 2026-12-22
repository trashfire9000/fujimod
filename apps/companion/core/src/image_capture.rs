//! One synchronous call on the Apple shell's serial worker. No Rust pointer
//! crosses an asynchronous callback. ImageCaptureCore owns the PTP session.
use crate::native::{Bytes, output};
use fujimod_fuji_ptp::tether::{PreviewLimits, Tether, Timing};
use fujimod_ptp::{
    self as ptp, HostPackets, ManagedTransport, PacketHandler, PacketReply, Session,
};
use fujimod_raw_conversion::{development::Development, profile::Settings};
use serde::Deserialize;
use serde_json::json;
use std::{ffi::c_void, fs::File, io::Write, path::PathBuf, slice, time::Duration};

const MAX_FILE: usize = 128 << 20;
const MAX_METADATA: usize = 4 << 20;

struct Exchange {
    limit: usize,
    result: Option<ptp::Result<PacketReply>>,
}

// Called only on the worker, before Submit returns. All slices are borrowed.
#[unsafe(no_mangle)]
unsafe extern "C" fn fm_ic_reply(
    exchange: &mut Exchange,
    data: *const u8,
    length: usize,
    response: *const u8,
    response_len: usize,
) {
    exchange.result = Some(
        if exchange.result.is_some()
            || length > exchange.limit
            || !(12..=32).contains(&response_len)
            || response.is_null()
            || (length > 0 && data.is_null())
        {
            Err(ptp::Error::Protocol(
                "invalid ImageCaptureCore reply".into(),
            ))
        } else {
            Ok(PacketReply {
                data: (length > 0).then(|| unsafe { slice::from_raw_parts(data, length) }.to_vec()),
                response: unsafe { slice::from_raw_parts(response, response_len) }.to_vec(),
            })
        },
    );
}

type Submit = extern "C" fn(*mut c_void, *const u8, usize, *const u8, usize, usize, *mut Exchange);
struct Camera {
    context: *mut c_void,
    submit: Submit,
}
impl PacketHandler for Camera {
    async fn submit(
        &mut self,
        command: Vec<u8>,
        data: Option<Vec<u8>>,
        limit: usize,
    ) -> ptp::Result<PacketReply> {
        let mut exchange = Exchange {
            limit,
            result: None,
        };
        let (payload, length) = data
            .as_ref()
            .map_or((std::ptr::null(), 0), |v| (v.as_ptr(), v.len()));
        (self.submit)(
            self.context,
            command.as_ptr(),
            command.len(),
            payload,
            length,
            limit,
            &mut exchange,
        );
        exchange.result.unwrap_or(Err(ptp::Error::Ended))
    }
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    Identify,
    Storage,
    Handles {
        storage: u32,
    },
    Info {
        handle: u32,
    },
    Thumbnail {
        handle: u32,
    },
    Partial {
        handle: u32,
        offset: u32,
        length: u32,
    },
    TetherPreview,
    Develop {
        settings: Box<Settings>,
        destination: PathBuf,
    },
}

type Attached = Session<ManagedTransport<HostPackets<Camera>>>;

async fn preview(session: &mut Attached) -> Result<Vec<u8>, String> {
    let mut tether = Tether::usb(session, Timing::default())
        .await
        .map_err(|e| e.to_string())?;
    let read: ptp::Result<_> = async {
        tether.start_live_view().await?;
        let limits = PreviewLimits {
            max_handles: 32,
            max_frame_bytes: MAX_METADATA,
        };
        for _ in 0..20 {
            if let Some(mut frame) = tether.preview_frame_buffered(limits, || false).await? {
                tether.release_preview(&mut frame, || false).await?;
                return Ok(frame.jpeg().to_vec());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(ptp::Error::Transport("no tether preview".into()))
    }
    .await;
    let release = tether.release().await;
    match (read, release) {
        (Ok(bytes), Ok(())) => Ok(bytes),
        (Err(e), Ok(())) => Err(e.to_string()),
        (_, Err(e)) => Err(format!("tether cleanup failed: {e}")),
    }
}

async fn perform(session: &mut Attached, request: Request, raf: &[u8]) -> Result<Vec<u8>, String> {
    let error = |e: ptp::Error| e.to_string();
    let value = match request {
        Request::Identify => {
            let info = session.device_info().await.map_err(error)?;
            json!({"manufacturer":info.manufacturer, "model":info.model, "firmware":info.device_version})
        }
        Request::Storage => json!(session.storage_ids().await.map_err(error)?),
        Request::Handles { storage } => json!(session.handles(storage, 0, 0).await.map_err(error)?),
        Request::Info { handle } => {
            let info = session.object_info(handle).await.map_err(error)?;
            json!({"name":info.filename, "size":info.size, "format":info.format, "storage":info.storage})
        }
        Request::Thumbnail { handle } => return session.thumbnail(handle).await.map_err(error),
        Request::Partial {
            handle,
            offset,
            length,
        } => {
            if length == 0 || length as usize > MAX_METADATA || offset.checked_add(length).is_none()
            {
                return Err("invalid SD card file range".into());
            }
            return session.partial(handle, offset, length).await.map_err(error);
        }
        Request::TetherPreview => return preview(session).await,
        Request::Develop {
            settings,
            destination,
        } => {
            if !raf.starts_with(b"FUJIFILMCCD-RAW ") || destination.exists() {
                return Err("expected RAF data and a new output file".into());
            }
            settings.words()?;
            let mut job = Development::upload(session, raf).await?;
            job.start(&settings).await?;
            job.wait(Duration::from_secs(60))
                .await?
                .ok_or("conversion timed out")?;
            let image = job.download().await?;
            let mut file = File::create_new(destination).map_err(|e| e.to_string())?;
            file.write_all(&image.bytes)
                .and_then(|()| file.sync_all())
                .map_err(|e| e.to_string())?;
            job.acknowledge_saved().await?;
            json!({"format":image.format, "bytes":image.bytes.len()})
        }
    };
    Ok(value.to_string().into_bytes())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fm_ic_run(
    context: *mut c_void,
    submit: Submit,
    next: &mut u32,
    request: *const u8,
    request_len: usize,
    raf: *const u8,
    raf_len: usize,
    result: &mut Bytes,
) -> bool {
    let mut run = || -> Result<Vec<u8>, String> {
        if request.is_null()
            || request_len > 65536
            || raf_len > MAX_FILE
            || (raf_len > 0 && raf.is_null())
        {
            return Err("invalid ImageCaptureCore request size".into());
        }
        let request: Request =
            serde_json::from_slice(unsafe { slice::from_raw_parts(request, request_len) })
                .map_err(|e| e.to_string())?;
        let raf = if raf_len == 0 {
            &[][..]
        } else {
            unsafe { slice::from_raw_parts(raf, raf_len) }
        };
        let cap = if matches!(request, Request::Develop { .. }) {
            MAX_FILE
        } else {
            MAX_METADATA
        };
        let packets = HostPackets::new(Camera { context, submit }, cap, cap);
        let mut session = Session::attached(ManagedTransport::new(packets), *next);
        let response = futures_lite::future::block_on(perform(&mut session, request, raf));
        *next = session.next_transaction();
        response
    };
    let response = run();
    let success = response.is_ok();
    *result = output(|out| {
        *out = response.unwrap_or_else(String::into_bytes);
        Ok(())
    });
    success
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fm_ic_event(packet: *const u8, length: usize) -> Bytes {
    output(|out| {
        if !packet.is_null()
            && (12..=24).contains(&length)
            && let Ok(event) = ptp::Event::parse(unsafe { slice::from_raw_parts(packet, length) })
        {
            *out =
                json!({"code":event.code, "transaction":event.transaction, "params":event.params})
                    .to_string()
                    .into_bytes();
        }
        Ok(())
    })
}
