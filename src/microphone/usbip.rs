//! One USB/IP import for the local usbip-win2 controller.
//! Wire format: https://www.kernel.org/doc/html/latest/usb/usbip_protocol.html
use super::{
    BUS, Feed,
    uac2::{self, Controls, Identity},
};
use std::{
    collections::VecDeque,
    io::{self, ErrorKind::InvalidData},
    net::{Ipv4Addr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener as Listener, tcp::ReadHalf},
    sync::oneshot,
    time::sleep_until,
};
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};

const MICROFRAME_NS: u64 = 125_000;
const STALL: i32 = -32;
const CANCELLED: i32 = -104;

pub(super) struct Server {
    pub port: u16,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub fn start(feed: Arc<Feed>, id: Identity) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (stop, stopped) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("mic-usbip".into())
            .spawn(move || {
                // SAFETY: pair each successful timer resolution request with its release.
                let fine_timer = unsafe { timeBeginPeriod(1) == 0 };
                runtime.block_on(async {
                    tokio::select! {
                        _ = stopped => {}
                        result = serve(listener, &feed, &id) => {
                            if let Err(error) = result {
                                eprintln!("Microphone USB/IP connection ended: {error}");
                            }
                        }
                    }
                });
                if fine_timer {
                    unsafe {
                        timeEndPeriod(1);
                    }
                }
            })?;
        Ok(Self {
            port,
            stop: Some(stop),
            worker: Some(worker),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Closing the one-shot connection detaches only our microphone.
        // Dropping the sender wakes even a partial read or blocked write.
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes[..4].try_into().unwrap())
}

fn import_reply(id: &Identity) -> Vec<u8> {
    let mut reply = vec![1, 0x11, 0, 3, 0, 0, 0, 0];
    reply.extend(format!("/virtual/faderbird/{BUS}").bytes());
    reply.resize(8 + 256, 0);
    reply.extend(BUS.bytes());
    reply.resize(8 + 256 + 32, 0);
    reply.extend([1u32, 1, 3].into_iter().flat_map(u32::to_be_bytes)); // bus, device, high speed
    let d = id.descriptor();
    for pair in d[8..14].as_chunks::<2>().0 {
        reply.extend([pair[1], pair[0]]);
    }
    reply.extend(&d[4..7]);
    reply.extend([1, 1, 2]); // active configuration, configurations, interfaces
    reply
}

struct Request {
    header: [u8; 48],
    payload: Vec<u8>,
    packets: Vec<u8>,
}

impl Request {
    async fn read(reader: &mut ReadHalf<'_>) -> io::Result<Self> {
        let mut header = [0; 48];
        reader.read_exact(&mut header).await?;
        let mut payload = vec![];
        let mut packets = vec![];
        match word(&header) {
            1 => {
                let direction = word(&header[12..]);
                let length = word(&header[24..]);
                let count = match word(&header[32..]) {
                    u32::MAX => 0, // non-isochronous
                    n => n,
                };
                if direction > 1 || length > 4 * 1024 * 1024 || count > 1024 {
                    return Err(InvalidData.into());
                }
                if direction == 0 {
                    payload.resize(length as usize, 0);
                    reader.read_exact(&mut payload).await?;
                }
                packets.resize(count as usize * 16, 0);
                reader.read_exact(&mut packets).await?;
            }
            2 => {} // unlink
            _ => return Err(InvalidData.into()),
        }
        Ok(Self {
            header,
            payload,
            packets,
        })
    }

    fn sequence(&self) -> u32 {
        word(&self.header[4..])
    }

    fn reply(&self, status: i32, actual: usize) -> Vec<u8> {
        let mut bytes = vec![0; 48];
        let command = word(&self.header);
        bytes[..4].copy_from_slice(&(command + 2).to_be_bytes());
        bytes[4..8].copy_from_slice(&self.header[4..8]);
        bytes[20..24].copy_from_slice(&status.to_be_bytes());
        if command == 1 {
            bytes[24..28].copy_from_slice(&(actual as u32).to_be_bytes());
            bytes[28..36].copy_from_slice(&self.header[28..36]);
        }
        bytes
    }

    fn control(&self, id: &Identity, controls: &mut Controls) -> Vec<u8> {
        let Some(mut data) = controls.respond(id, &self.header[40..], &self.payload) else {
            return self.reply(STALL, 0);
        };
        if word(&self.header[12..]) == 0 {
            return self.reply(0, self.payload.len());
        }
        data.truncate(word(&self.header[24..]) as usize);
        let mut reply = self.reply(0, data.len());
        reply.extend(data);
        reply
    }
}

struct Capture {
    request: Request,
    start: u64,
    end: u64,
}

impl Capture {
    fn complete(mut self, feed: &Feed) -> Vec<u8> {
        let frames = self.request.packets.len() / 16 * uac2::FRAMES;
        let mut samples = vec![0; frames * 2];
        feed.capture(
            self.start / MICROFRAME_NS * uac2::FRAMES as u64,
            &mut samples,
        );
        let mut reply = self.request.reply(0, 0);
        // USB/IP packs IN data contiguously, followed by the original packet
        // offsets and capacities with updated actual lengths and statuses.
        for (packet, audio) in self
            .request
            .packets
            .as_chunks_mut::<16>()
            .0
            .iter_mut()
            .zip(samples.as_chunks::<{ uac2::FRAMES * 2 }>().0)
        {
            let bytes = (word(&packet[4..]) as usize).min(uac2::PACKET_BYTES) / 8 * 8;
            reply.extend(audio[..bytes / 4].iter().flat_map(|s| s.to_le_bytes()));
            packet[8..12].copy_from_slice(&(bytes as u32).to_be_bytes());
            packet[12..].fill(0);
        }
        let actual = (reply.len() - 48) as u32;
        reply[24..28].copy_from_slice(&actual.to_be_bytes());
        reply.extend(self.request.packets);
        reply
    }
}

async fn serve(listener: TcpListener, feed: &Feed, id: &Identity) -> io::Result<()> {
    let (mut socket, _) = Listener::from_std(listener)?.accept().await?;
    socket.set_nodelay(true)?;
    let mut import = [0; 40];
    socket.read_exact(&mut import).await?;
    if import[..8] != [1, 0x11, 0x80, 3, 0, 0, 0, 0]
        || import[8..].split(|&b| b == 0).next() != Some(BUS.as_bytes())
    {
        socket.write_all(&[1, 0x11, 0, 3, 0, 0, 0, 1]).await?;
        return Ok(());
    }
    socket.write_all(&import_reply(id)).await?;
    let (mut reader, mut writer) = socket.split();
    let mut controls = Controls::default();
    let mut pending = VecDeque::<Capture>::new();
    let mut next = 0u64;
    loop {
        // Keep a partially read request alive while earlier audio becomes due.
        let mut read = std::pin::pin!(Request::read(&mut reader));
        let request = loop {
            let Some(first) = pending.front() else {
                break read.await?;
            };
            let deadline = feed.clock + Duration::from_nanos(first.end);
            tokio::select! {
                biased;
                _ = sleep_until(deadline.into()) => {
                    writer.write_all(&pending.pop_front().unwrap().complete(feed)).await?;
                }
                result = &mut read => break result?,
            }
        };
        let h = &request.header;
        let reply = if word(h) == 2 {
            let target = word(&h[20..]);
            let status =
                if let Some(i) = pending.iter().position(|c| c.request.sequence() == target) {
                    pending.remove(i);
                    next = pending.back().map_or(0, |c| c.end);
                    CANCELLED
                } else {
                    0
                };
            request.reply(status, 0)
        } else if word(&h[16..]) == 0 && request.packets.is_empty() {
            request.control(id, &mut controls)
        } else if word(&h[12..]) == 1
            && word(&h[16..]) == u32::from(uac2::ENDPOINT & 0x7f)
            && !request.packets.is_empty()
        {
            let length = word(&h[24..]);
            let mut previous_end = 0;
            if pending.len() >= 128
                || request.packets.as_chunks::<16>().0.iter().any(|p| {
                    let offset = word(p);
                    let capacity = word(&p[4..]);
                    if offset < previous_end || offset > length || capacity > length - offset {
                        return true;
                    }
                    previous_end = offset + capacity;
                    false
                })
            {
                return Err(InvalidData.into());
            }
            let now = feed.now_ns();
            // Preserve sample continuity through scheduler jitter. After idle,
            // restart on the current microframe instead of replaying old audio.
            if next == 0 || now > next + 20_000_000 {
                next = now - now % MICROFRAME_NS;
            }
            let start = next;
            next += request.packets.len() as u64 / 16 * MICROFRAME_NS;
            pending.push_back(Capture {
                request,
                start,
                end: next,
            });
            continue;
        } else {
            request.reply(STALL, 0)
        };
        writer.write_all(&reply).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::N;

    #[test]
    fn usb_capture_is_stereo_48k_and_silent_after_stop() {
        let feed = Arc::new(Feed::new());
        let mut writer = feed.writer();
        let start = (writer.next + super::super::LEAD) * 10_000_000;
        writer.write(&[[0.25, -0.5]; N]);
        let capture = || {
            let mut packets = Vec::new();
            for i in 0..80u32 {
                packets.extend([i * 48, 48, 0, 0].into_iter().flat_map(u32::to_be_bytes));
            }
            let mut header = [0; 48];
            header[3] = 1;
            header[35] = 80;
            Capture {
                request: Request {
                    header,
                    packets,
                    payload: vec![],
                },
                start,
                end: start + 10_000_000,
            }
            .complete(&feed)
        };
        let reply = capture();
        assert_eq!(word(&reply[24..]), 3840);
        let (audio, packets) = reply[48..].split_at(3840);
        for frame in audio.as_chunks::<8>().0 {
            assert_eq!(frame[..4], (1i32 << 29).to_le_bytes());
            assert_eq!(frame[4..], (-(1i32 << 30)).to_le_bytes());
        }
        assert_eq!(packets.len(), 80 * 16);
        assert!(
            packets
                .as_chunks::<16>()
                .0
                .iter()
                .all(|p| word(&p[8..]) == 48)
        );
        drop(writer);
        assert!(capture()[48..48 + 3840].iter().all(|&v| v == 0));
    }

    #[test]
    fn controller_can_import_and_read_the_microphone_name() {
        use std::{
            io::{Read, Write},
            net::TcpStream,
        };
        let server = Server::start(Arc::new(Feed::new()), uac2::MIC).unwrap();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut import = [0; 40];
        import[..4].copy_from_slice(&[1, 0x11, 0x80, 3]);
        import[8..11].copy_from_slice(b"1-1");
        client.write_all(&import).unwrap();
        let mut device = [0; 320];
        client.read_exact(&mut device).unwrap();
        assert_eq!(&device[..8], &[1, 0x11, 0, 3, 0, 0, 0, 0]);
        assert_eq!(&device[308..314], &[0x12, 9, 0, 1, 1, 1]);
        let mut request = [0; 48];
        request[3] = 1;
        request[7] = 42;
        request[15] = 1;
        request[27] = 255;
        request[40..].copy_from_slice(&[0x80, 6, 2, 3, 9, 4, 255, 0]);
        client.write_all(&request).unwrap();
        let mut reply = [0; 48];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(word(&reply), 3);
        assert_eq!(word(&reply[4..]), 42);
        let mut name = vec![0; word(&reply[24..]) as usize];
        client.read_exact(&mut name).unwrap();
        assert_eq!(
            name[2..],
            "Faderbird Mic"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        drop(server);
        assert_eq!(client.read(&mut reply).unwrap(), 0);
    }
}
