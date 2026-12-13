//! Keep failures local to a single input. A quiet packet is still a packet:
//! neither a noise gate nor a hardware mute should trigger the backup mic.
use super::*;
use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(1);
const STALLED: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Path {
    Primary,
    Backup,
    Offline,
}

struct Slot<S> {
    stream: Option<S>,
    last_packet: Instant,
    ready: bool,
}

impl<S> Slot<S> {
    fn new(stream: Option<S>, now: Instant) -> Self {
        Self {
            stream,
            last_packet: now,
            ready: false,
        }
    }

    fn poll(
        &mut self,
        now: Instant,
        read: &mut impl FnMut(&mut S) -> Result<Option<Block>>,
    ) -> Option<Block> {
        match read(self.stream.as_mut()?) {
            Ok(Some(block)) => {
                self.last_packet = now;
                self.ready = true;
                Some(block)
            }
            Ok(None) if now.duration_since(self.last_packet) < STALLED => {
                self.ready.then_some(SILENCE)
            }
            _ => {
                *self = Self::new(None, now);
                None
            }
        }
    }
}

pub(super) struct Capture<S> {
    primary: Slot<S>,
    backup: Slot<S>,
    retry: Instant,
    pub path: Path,
}

impl<S> Capture<S> {
    pub fn new(
        c: &Channel,
        now: Instant,
        mut open: impl FnMut(&Device) -> Result<S>,
    ) -> Result<Self> {
        let primary = match open(&c.source) {
            Ok(stream) => Some(stream),
            Err(e) if c.source.media() && c.fallback.is_none() => return Err(e),
            Err(_) => None,
        };
        let backup = if primary.is_none() {
            c.fallback.as_ref().and_then(|d| open(d).ok())
        } else {
            None
        };
        Ok(Self {
            path: if primary.is_some() {
                Path::Primary
            } else {
                Path::Offline
            },
            primary: Slot::new(primary, now),
            backup: Slot::new(backup, now),
            retry: now + RETRY,
        })
    }

    pub fn read(
        &mut self,
        c: &Channel,
        now: Instant,
        mut open: impl FnMut(&Device) -> Result<S>,
        mut read: impl FnMut(&mut S) -> Result<Option<Block>>,
    ) -> Result<Block> {
        // Never reconnect a process ID. Windows may already have reused it.
        if c.source.media()
            && let Some(stream) = &mut self.primary.stream
        {
            match read(stream) {
                Ok(block) => return Ok(block.unwrap_or(SILENCE)),
                Err(e) if c.fallback.is_none() => return Err(e),
                Err(_) => self.primary.stream = None,
            }
        }
        let retry = self.primary.stream.is_none() && now >= self.retry;
        if retry && !c.source.media() {
            self.primary = Slot::new(open(&c.source).ok(), now);
        }
        if let Some(block) = self.primary.poll(now, &mut read) {
            // Keep an active backup until the primary delivers real frames.
            self.backup.stream = None;
            self.path = Path::Primary;
            return Ok(block);
        }
        if self.path == Path::Primary && self.primary.stream.is_some() {
            return Ok(SILENCE);
        }
        if retry || self.path == Path::Primary {
            self.retry = now + RETRY;
            if self.backup.stream.is_none()
                && let Some(d) = &c.fallback
            {
                self.backup = Slot::new(open(d).ok(), now);
            }
        }
        if let Some(block) = self.backup.poll(now, &mut read) {
            self.path = Path::Backup;
            return Ok(block);
        }
        self.path = Path::Offline;
        Ok(SILENCE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(id: &str) -> Device {
        Device {
            id: id.into(),
            name: "USB mic".into(),
        }
    }
    #[test]
    fn unplug_silences_just_that_input_until_the_same_id_returns() {
        let ch = Channel::new(mic("one"), 1);
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |d| Ok(d.id.clone())).unwrap();
        let mut attempts = 0;
        let mut reopen = |d: &Device| {
            attempts += 1;
            assert_eq!(d.id, "one");
            ensure!(attempts == 2, "still offline");
            Ok(d.id.clone())
        };
        let speech = [[0.25, 0.25]; N];
        let mut tick = |ms, failed: bool| {
            let block = input
                .read(&ch, start + Duration::from_millis(ms), &mut reopen, |_| {
                    ensure!(!failed, "unplugged");
                    Ok(Some(speech))
                })
                .unwrap();
            (input.path, block)
        };
        assert_eq!(tick(10, false), (Path::Primary, speech));
        assert_eq!(tick(20, true), (Path::Offline, SILENCE));
        for ms in [30, 1000, 1020, 1050, 2010] {
            assert_eq!(tick(ms, false), (Path::Offline, SILENCE));
        }
        assert_eq!(tick(2020, false), (Path::Primary, speech));
        assert_eq!(attempts, 2);
    }

    #[test]
    fn backup_stays_live_until_the_primary_stream_produces_frames() {
        let mut ch = Channel::new(mic("one"), 1);
        ch.fallback = Some(mic("two"));
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |d| {
            ensure!(d.id == "two", "unplugged at launch");
            Ok(false)
        })
        .unwrap();
        let backup = [[0.2, 0.3]; N];
        let mut tick = |ms, present: bool, has_packet: bool| {
            let block = input
                .read(
                    &ch,
                    start + Duration::from_millis(ms),
                    |d| Ok(d.id == "one"),
                    |primary| {
                        if *primary {
                            ensure!(present, "driver failed");
                            Ok(has_packet.then_some(SILENCE))
                        } else {
                            Ok(Some(backup))
                        }
                    },
                )
                .unwrap();
            (input.path, block)
        };
        assert_eq!(tick(10, false, false), (Path::Backup, backup));
        assert_eq!(tick(1000, false, false), (Path::Backup, backup));
        assert_eq!(tick(2000, true, false), (Path::Backup, backup));
        assert_eq!(tick(2020, true, true), (Path::Primary, SILENCE));
        // Actual silent audio is healthy. A stalled callback is not.
        assert_eq!(tick(3000, true, true), (Path::Primary, SILENCE));
        assert_eq!(tick(4990, true, false), (Path::Primary, SILENCE));
        assert_eq!(tick(5000, true, false), (Path::Backup, backup));
    }

    #[test]
    fn both_mics_can_drop_and_reconnect_without_choosing_a_system_default() {
        let mut ch = Channel::new(mic("left"), 1);
        ch.fallback = Some(mic("right"));
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |d| Ok(d.id.clone())).unwrap();
        let mut tick = |ms, active: &str| {
            input
                .read(
                    &ch,
                    start + Duration::from_millis(ms),
                    |d| {
                        ensure!(d.id == active, "absent");
                        Ok(d.id.clone())
                    },
                    |id| {
                        ensure!(id == active, "disconnected");
                        Ok(Some(SILENCE))
                    },
                )
                .unwrap();
            input.path
        };
        assert_eq!(tick(10, "right"), Path::Backup);
        assert_eq!(tick(20, "other"), Path::Offline);
        assert_eq!(tick(1010, "right"), Path::Backup);
        assert_eq!(tick(2010, "left"), Path::Primary);
    }

    #[test]
    fn process_capture_does_not_retry_a_possibly_reused_pid() {
        let ch = Channel::new(mic("pid:42"), 1);
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |_| Ok(())).unwrap();
        let read = input.read(
            &ch,
            start + STALLED,
            |_| panic!("unexpected PID reopen"),
            |_| Ok(None),
        );
        assert_eq!(read.unwrap(), SILENCE);
        assert_eq!(input.path, Path::Primary);
        assert!(
            input
                .read(
                    &ch,
                    start + STALLED,
                    |_| panic!("unexpected PID reopen"),
                    |_| anyhow::bail!("process closed")
                )
                .is_err()
        );
    }
}
