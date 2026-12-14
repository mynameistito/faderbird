//! Keep failures local to a single device. A quiet packet is still a packet:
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

pub(super) struct Slot<S> {
    pub stream: Option<S>,
    last_packet: Instant,
    retry: Instant,
    ready: bool,
    pub error: Option<Arc<str>>,
}

impl<S> Slot<S> {
    pub fn idle(now: Instant) -> Self {
        Self {
            stream: None,
            last_packet: now,
            retry: now,
            ready: false,
            error: None,
        }
    }

    fn failed(&mut self, now: Instant, error: anyhow::Error) {
        self.stream = None;
        self.ready = false;
        self.error = Some(format!("{error:#}").into());
        self.retry = now + RETRY;
    }

    fn open(&mut self, now: Instant, open: impl FnOnce() -> Result<S>) {
        if self.stream.is_none() && now >= self.retry {
            match open() {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.last_packet = now;
                }
                Err(error) => self.failed(now, error),
            }
        }
    }

    // A monitor or a playback reference has no microphone warm-up phase.
    // The first successful I/O confirms recovery for these devices.
    pub fn use_stream<T>(
        &mut self,
        now: Instant,
        open: impl FnOnce() -> Result<S>,
        operation: impl FnOnce(&mut S) -> Result<T>,
    ) -> Option<T> {
        self.open(now, open);
        match operation(self.stream.as_mut()?) {
            Ok(value) => {
                self.error = None;
                Some(value)
            }
            Err(e) => {
                self.failed(now, e);
                None
            }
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
                self.error = None;
                Some(block)
            }
            Ok(None) if now.duration_since(self.last_packet) < STALLED => {
                self.ready.then_some(SILENCE)
            }
            result => {
                self.failed(
                    now,
                    result
                        .err()
                        .unwrap_or_else(|| anyhow::anyhow!("No microphone frames for two seconds")),
                );
                None
            }
        }
    }
}

pub(super) struct Capture<S> {
    primary: Slot<S>,
    backup: Slot<S>,
    pub path: Path,
}

impl<S> Capture<S> {
    pub fn new(c: &Channel, now: Instant, mut open: impl FnMut(&Device) -> Result<S>) -> Self {
        let mut primary = Slot::idle(now);
        let mut backup = Slot::idle(now);
        // An edit may recreate the input after its player has exited. Keep
        // that source silent instead of opening a different process by PID.
        let path = match check_app(&c.source).and_then(|()| open(&c.source)) {
            Ok(stream) => {
                primary.stream = Some(stream);
                Path::Primary
            }
            Err(e) => {
                primary.failed(now, e);
                if let Some(d) = &c.fallback {
                    backup.open(now, || open(d));
                }
                Path::Offline
            }
        };
        Self {
            path,
            primary,
            backup,
        }
    }

    pub fn streams_mut(&mut self) -> impl Iterator<Item = &mut S> {
        self.primary
            .stream
            .iter_mut()
            .chain(&mut self.backup.stream)
    }

    pub fn error(&self) -> Option<&Arc<str>> {
        // Both slots set their own deadline to failure time + RETRY.
        [&self.primary, &self.backup]
            .into_iter()
            .filter_map(|slot| slot.error.as_ref().map(|error| (slot.retry, error)))
            .max_by_key(|(deadline, _)| *deadline)
            .map(|(_, error)| error)
    }

    pub fn read(
        &mut self,
        c: &Channel,
        now: Instant,
        mut open: impl FnMut(&Device) -> Result<S>,
        mut read: impl FnMut(&mut S) -> Result<Option<Block>>,
    ) -> Block {
        if c.source.playback_id().is_some() {
            // A playback endpoint has a stable ID. A paused endpoint can
            // legitimately deliver no packets indefinitely.
            if let Some(block) = self.primary.use_stream(now, || open(&c.source), &mut read) {
                if self.path != Path::Primary {
                    self.backup = Slot::idle(now);
                }
                self.path = Path::Primary;
                return block.unwrap_or(SILENCE);
            }
        } else if c.source.app().is_some() {
            // No audio is normal during pauses. Never reconnect a process ID,
            // which may already have been reused by an unrelated application.
            if let Some(stream) = &mut self.primary.stream {
                match read(stream) {
                    Ok(block) => return block.unwrap_or(SILENCE),
                    Err(e) => self.primary.failed(now, e),
                }
            }
        } else {
            self.primary.open(now, || open(&c.source));
            if let Some(block) = self.primary.poll(now, &mut read) {
                // A newly opened primary must deliver frames before it can
                // replace an active backup.
                if self.path != Path::Primary {
                    self.backup = Slot::idle(now);
                }
                self.path = Path::Primary;
                return block;
            }
            if self.path == Path::Primary && self.primary.stream.is_some() {
                return SILENCE;
            }
        }
        if let Some(d) = &c.fallback {
            self.backup.open(now, || open(d));
            if let Some(block) = self.backup.poll(now, &mut read) {
                self.path = Path::Backup;
                return block;
            }
        }
        self.path = Path::Offline;
        SILENCE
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
    fn playback_retries_the_same_endpoint_and_accepts_a_quiet_stream() {
        let ch = Channel::new(mic("headset").loopback(), 1);
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |_| Ok(()));
        input.read(
            &ch,
            start,
            |_| unreachable!(),
            |_| anyhow::bail!("detached"),
        );
        assert_eq!(input.path, Path::Offline);
        assert_eq!(input.error().map(AsRef::as_ref), Some("detached"));
        input.read(
            &ch,
            start + RETRY / 2,
            |_| unreachable!(),
            |_| unreachable!(),
        );
        input.read(
            &ch,
            start + RETRY,
            |d| {
                assert_eq!(d.playback_id(), Some("headset"));
                Ok(())
            },
            |_| Ok(None),
        );
        assert_eq!(input.path, Path::Primary);
        assert!(input.error().is_none());
        let audio = [[0.2; 2]; N];
        assert_eq!(
            input.read(
                &ch,
                start + RETRY + STALLED,
                |_| unreachable!(),
                |_| Ok(Some(audio))
            ),
            audio
        );
    }

    #[test]
    fn unverified_and_reused_app_ids_cannot_be_added() {
        let pid = std::process::id();
        let old = mic(&format!("pid:{pid}:1"));
        let mut devices = Devices {
            apps: vec![mic(&format!("pid:{pid}:2"))],
            ..Devices::default()
        };
        assert!(devices.new_channel(old.clone(), 1).is_err());
        // Even if an invalid ID made it into a cached inventory, both
        // selection and worker setup must reject it.
        for d in [old, mic(&format!("pid:{pid}"))] {
            devices.paused_apps = vec![d.clone()];
            assert!(devices.new_channel(d.clone(), 1).is_err());
            let ch = Channel::new(d, 1);
            let capture =
                Capture::<()>::new(&ch, Instant::now(), |_| panic!("unverified process opened"));
            assert_eq!(capture.path, Path::Offline);
        }
    }

    #[test]
    fn stale_app_is_never_opened_after_an_edit() {
        let ch = Channel::new(mic(&format!("pid:{}:1", std::process::id())), 1);
        let now = Instant::now();
        let mut capture = Capture::<()>::new(&ch, now, |_| panic!("stale app opened"));
        assert_eq!(capture.path, Path::Offline);
        let block = capture.read(
            &ch,
            now + RETRY,
            |_| panic!("reopened stale PID"),
            |_| unreachable!(),
        );
        assert_eq!(block, SILENCE);
    }

    #[test]
    fn unplug_silences_just_that_input_until_the_same_id_returns() {
        let ch = Channel::new(mic("one"), 1);
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |d| Ok(d.id.clone()));
        let mut attempts = 0;
        let mut reopen = |d: &Device| {
            attempts += 1;
            assert_eq!(d.id, "one");
            ensure!(attempts == 2, "still offline");
            Ok(d.id.clone())
        };
        let speech = [[0.25, 0.25]; N];
        let mut tick = |ms, failed: bool| {
            let block = input.read(&ch, start + Duration::from_millis(ms), &mut reopen, |_| {
                ensure!(!failed, "unplugged");
                Ok(Some(speech))
            });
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
        });
        let backup = [[0.2, 0.3]; N];
        let mut tick = |ms, present: bool, has_packet: bool| {
            let block = input.read(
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
            );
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
        let mut input = Capture::new(&ch, start, |d| Ok(d.id.clone()));
        let mut tick = |ms, active: &str| {
            input.read(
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
            );
            input.path
        };
        assert_eq!(tick(10, "right"), Path::Backup);
        assert_eq!(tick(20, "other"), Path::Offline);
        assert_eq!(tick(1020, "right"), Path::Backup);
        assert_eq!(tick(2020, "left"), Path::Primary);
    }

    #[test]
    fn backup_can_reopen_during_primary_startup() {
        let mut ch = Channel::new(mic("primary"), 1);
        ch.fallback = Some(mic("backup"));
        let start = Instant::now();
        let mut input = Capture::new(&ch, start, |d| {
            ensure!(d.id == "backup", "48 kHz not supported");
            Ok(false)
        });
        assert_eq!(
            input.error().map(|e| e.as_ref()),
            Some("48 kHz not supported")
        );
        let tick = |input: &mut Capture<bool>, ms: u64| {
            input.read(
                &ch,
                start + Duration::from_millis(ms),
                |d| Ok(d.id == "primary"),
                |is_primary| {
                    if *is_primary {
                        return Ok((ms >= 2600).then_some(SILENCE));
                    }
                    ensure!(ms != 1100, "backup detached");
                    Ok(Some(SILENCE))
                },
            );
            input.path
        };
        assert_eq!(tick(&mut input, 10), Path::Backup);
        assert_eq!(tick(&mut input, 1000), Path::Backup);
        assert_eq!(tick(&mut input, 1100), Path::Offline);
        assert_eq!(input.error().map(|e| e.as_ref()), Some("backup detached"));
        assert_eq!(tick(&mut input, 2100), Path::Backup);
        assert_eq!(
            input.error().map(|e| e.as_ref()),
            Some("48 kHz not supported")
        );
        assert_eq!(tick(&mut input, 2600), Path::Primary);
        assert!(input.error().is_none());
    }

    #[test]
    fn process_capture_does_not_retry_a_possibly_reused_pid() {
        let ch = Channel::new(mic("pid:42:123"), 1);
        let start = Instant::now();
        let mut input = Capture {
            primary: Slot {
                stream: Some(()),
                ..Slot::idle(start)
            },
            backup: Slot::idle(start),
            path: Path::Primary,
        };
        let read = input.read(
            &ch,
            start + STALLED,
            |_| panic!("unexpected PID reopen"),
            |_| Ok(None),
        );
        assert_eq!(read, SILENCE);
        assert_eq!(input.path, Path::Primary);
        let closed = input.read(
            &ch,
            start + STALLED,
            |_| panic!("unexpected PID reopen"),
            |_| anyhow::bail!("process closed"),
        );
        assert_eq!(closed, SILENCE);
        assert_eq!(input.path, Path::Offline);
        assert_eq!(input.error().unwrap().as_ref(), "process closed");
    }
}
