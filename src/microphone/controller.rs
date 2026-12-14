//! Native interface to the signed usbip-win2 v0.9.8.1 controller.
//! Wire layout: include/usbip/vhci.h, ioctl::plugin_hardware.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    ptr::null,
};
use windows_sys::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CR_BUFFER_SMALL,
            CR_SUCCESS,
        },
        System::IO::DeviceIoControl,
    },
    core::GUID,
};

const VHCI: GUID = GUID::from_u128(0xb4030c06_dc5f_4fcc_87eb_e5515a0935c0);
// FILE_DEVICE_UNKNOWN, read/write access, function 0x806, METHOD_BUFFERED.
const ATTACH_ONCE: u32 = 0x0022_e018;

pub(super) fn path() -> Result<OsString> {
    loop {
        let mut len = 0;
        // SAFETY: static interface GUID, no device filter, writable length.
        let result = unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &VHCI, null(), 0) };
        ensure!(
            result == CR_SUCCESS,
            "USB/IP controller lookup failed ({result})"
        );
        ensure!(len > 1, "Install the Faderbird Mic driver in Routing");
        let mut paths = vec![0; len as usize];
        // SAFETY: paths holds len UTF-16 units, including the list terminator.
        let result =
            unsafe { CM_Get_Device_Interface_ListW(&VHCI, null(), paths.as_mut_ptr(), len, 0) };
        if result == CR_BUFFER_SMALL {
            continue;
        }
        ensure!(
            result == CR_SUCCESS,
            "USB/IP controller enumeration failed ({result})"
        );
        let end = paths
            .iter()
            .position(|&c| c == 0)
            .context("Invalid controller path")?;
        ensure!(end > 0, "USB/IP controller disconnected");
        return Ok(OsString::from_wide(&paths[..end]));
    }
}

// Size, port and hash are DWORDs. The location has 32/32/1025 byte
// strings and three padding bytes, then serial[16], event flag and padding.
fn request(port: u16) -> [u8; 1124] {
    let mut data = [0; 1124];
    data[..4].copy_from_slice(&1124u32.to_le_bytes());
    data[12..12 + super::BUS.len()].copy_from_slice(super::BUS.as_bytes());
    let service = port.to_string();
    data[44..44 + service.len()].copy_from_slice(service.as_bytes());
    data[76..85].copy_from_slice(b"127.0.0.1");
    data
}

pub(super) fn attach(port: u16) -> Result<()> {
    let controller = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(3)
        .open(path()?)?;
    let input = request(port);
    let mut reply = [0u32; 2];
    let mut written = 0;
    // SAFETY: synchronous buffered I/O. Both buffers and the controller
    // handle remain valid until the call returns.
    let ok = unsafe {
        DeviceIoControl(
            controller.as_raw_handle(),
            ATTACH_ONCE,
            input.as_ptr().cast(),
            input.len() as u32,
            reply.as_mut_ptr().cast(),
            8,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure!(
        written == 8 && (reply[1] as i32) > 0,
        "Invalid USB/IP attach response"
    );
    Ok(())
}

#[test]
fn one_shot_loopback_request() {
    let data = request(65535);
    assert_eq!(&data[..4], &1124u32.to_le_bytes());
    assert_eq!(&data[12..16], b"1-1\0");
    assert_eq!(&data[44..50], b"65535\0");
    assert_eq!(&data[76..86], b"127.0.0.1\0");
    assert!(data[86..].iter().all(|&b| b == 0));
}
