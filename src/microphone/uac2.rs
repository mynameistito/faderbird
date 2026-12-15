//! The single USB Audio Class 2 profile exposed by Faderbird.
//! Descriptor layout and controls adapted from usbip-audio (see THIRD_PARTY.md).
use super::NAME;

pub(super) const RATE: u32 = 48_000;
pub(super) const ENDPOINT: u8 = 0x82;
pub(super) const FRAMES: usize = RATE as usize / 8_000;
pub(super) const PACKET_BYTES: usize = FRAMES * 8;

// Prototype pid.codes pair. Keep the device identity stable across upgrades.
pub(super) const MIC: Identity = Identity {
    pid: 1,
    name: NAME,
    serial: "FaderbirdMic01",
};

pub(super) struct Identity {
    pub pid: u16,
    pub name: &'static str,
    pub serial: &'static str,
}

impl Identity {
    pub fn descriptor(&self) -> [u8; 18] {
        let [lo, hi] = self.pid.to_le_bytes();
        [
            18, 1, 0, 2, 0xef, 2, 1, 64, 9, 0x12, lo, hi, 1, 1, 1, 2, 3, 1,
        ]
    }

    fn string(&self, index: u8) -> Option<Vec<u8>> {
        let text = match index {
            0 => return Some(vec![4, 3, 9, 4]), // US English
            1 => "Faderbird",
            2 => self.name,
            3 => self.serial,
            _ => return None,
        };
        let mut bytes = vec![0, 3];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes[0] = bytes.len() as u8;
        Some(bytes)
    }
}

fn configuration() -> Vec<u8> {
    let mut d = vec![9, 2, 0, 0, 2, 1, 0, 0x80, 50];
    d.extend([8, 11, 0, 2, 1, 0, 0x20, 2]); // interface association
    d.extend([9, 4, 0, 0, 0, 1, 1, 0x20, 0]); // AudioControl
    d.extend([9, 0x24, 1, 0, 2, 8, 46, 0, 0]); // header + clock + two terminals
    d.extend([8, 0x24, 10, 1, 1, 5, 0, 0]); // fixed clock #1
    d.extend([17, 0x24, 2, 4, 1, 2, 0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0]); // stereo mic #4
    d.extend([12, 0x24, 3, 5, 1, 1, 0, 4, 1, 0, 0, 0]); // USB output #5
    d.extend([9, 4, 1, 0, 0, 1, 2, 0x20, 0]); // idle
    d.extend([9, 4, 1, 1, 1, 1, 2, 0x20, 0]); // streaming
    d.extend([16, 0x24, 1, 5, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0]); // PCM, L/R
    d.extend([6, 0x24, 2, 1, 4, 24]); // 24 valid bits in 32
    d.extend([7, 5, ENDPOINT, 0x0d, PACKET_BYTES as u8, 0, 1]);
    d.extend([8, 0x25, 1, 0, 0, 0, 0, 0]);
    let total = d.len() as u16;
    d[2..4].copy_from_slice(&total.to_le_bytes());
    d
}

#[derive(Default)]
pub(super) struct Controls {
    configuration: u8,
    alternate: u8,
}

impl Controls {
    /// USB setup fields are little-endian inside the network-order USB/IP header.
    /// None stalls unsupported requests.
    pub fn respond(&mut self, id: &Identity, setup: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let length = u16::from_le_bytes([setup[6], setup[7]]);
        let mut reply = match (setup[0], setup[1], value, index) {
            (0x80, 6, 0x100, _) => id.descriptor().to_vec(),
            (0x80, 6, 0x200, _) => configuration(),
            (0x80, 6, 0x300..=0x3ff, _) => id.string(value as u8)?,
            (0x80, 6, 0x600, _) => vec![10, 6, 0, 2, 0xef, 2, 1, 64, 1, 0],
            (0x80..=0x82, 0, _, _) => vec![0, 0],  // status
            (0, 5, _, _) | (2, 1, 0, _) => vec![], // address, clear halt
            (0, 9, 0..=1, _) => {
                self.configuration = value as u8;
                self.alternate = 0;
                vec![]
            }
            (0x80, 8, _, _) => vec![self.configuration],
            (1, 11, 0, 0) => vec![],
            (1, 11, 0..=1, 1) => {
                self.alternate = value as u8;
                vec![]
            }
            (0x81, 10, _, 0) => vec![0],
            (0x81, 10, _, 1) => vec![self.alternate],
            (0xa1, 1, 0x100, 0x100) => RATE.to_le_bytes().to_vec(),
            (0xa1, 2, 0x100, 0x100) => {
                let mut range = vec![1, 0];
                range.extend([RATE, RATE, 0].into_iter().flat_map(u32::to_le_bytes));
                range
            }
            (0xa1, 1, 0x200, 0x100) => vec![1], // clock valid
            (0x21, 1, 0x100, 0x100) if data == RATE.to_le_bytes() => vec![],
            _ => return None,
        };
        reply.truncate(length as usize);
        Some(reply)
    }
}
