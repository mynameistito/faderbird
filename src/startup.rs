use anyhow::{Context, Result, bail, ensure};
use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
            REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW,
            RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
    },
    core::w,
};

const RUN_KEY: *const u16 = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: *const u16 = w!("Faderbird");
const SETTINGS_KEY: *const u16 = w!(r"Software\VoxArc");
const CLOSE_TO_TRAY: *const u16 = w!("CloseToTray");
const MINIMIZED: *const u16 = w!("StartMinimized");
const MAX_RUN_COMMAND: usize = 260;

pub fn enabled() -> Result<bool> {
    let command = current_run_command()?;
    let Some(key) = Key::open_run(KEY_QUERY_VALUE).context("Open the Windows sign-in Run key")?
    else {
        return Ok(false);
    };
    Ok(key
        .run_entry(&command)
        .context("Read the Faderbird sign-in entry")?
        == RunEntry::Owned)
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    let command = current_run_command()?;
    let access = KEY_QUERY_VALUE | KEY_SET_VALUE;
    let key = if enabled {
        ensure!(
            command.len() <= MAX_RUN_COMMAND + 1,
            "The Faderbird executable path is too long for Windows sign-in launch"
        );
        Key::create(RUN_KEY, access).context("Open or create the Windows sign-in Run key")?
    } else {
        let Some(key) = Key::open_run(access).context("Open the Windows sign-in Run key")? else {
            return Ok(());
        };
        key
    };

    let entry = key
        .run_entry(&command)
        .context("Read the Faderbird sign-in entry")?;
    match entry.change(enabled)? {
        RunChange::Keep => Ok(()),
        RunChange::Write => {
            let data: Vec<u8> = command.into_iter().flat_map(u16::to_le_bytes).collect();
            key.write(RUN_VALUE, REG_SZ, &data)
                .context("Write the Faderbird sign-in entry")
        }
        RunChange::Delete => {
            // SAFETY: The key is open for value writes and RUN_VALUE is nul-terminated.
            let status = unsafe { RegDeleteValueW(key.0, RUN_VALUE) };
            match status {
                ERROR_FILE_NOT_FOUND => Ok(()),
                status => registry_result(status).context("Remove the Faderbird sign-in entry"),
            }
        }
    }
}

pub fn close_to_tray() -> Result<bool> {
    read_setting(CLOSE_TO_TRAY, true)
}

pub fn minimized() -> Result<bool> {
    read_setting(MINIMIZED, false)
}

pub fn set_minimized(enabled: bool) -> Result<()> {
    write_setting(MINIMIZED, enabled)
}

fn read_setting(name: *const u16, default: bool) -> Result<bool> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: The strings are nul-terminated and the output buffer holds `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            SETTINGS_KEY,
            name,
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    setting_value(status, value, default).context("Read the Faderbird preference")
}

pub fn set_close_to_tray(enabled: bool) -> Result<()> {
    write_setting(CLOSE_TO_TRAY, enabled)
}

fn write_setting(name: *const u16, enabled: bool) -> Result<()> {
    let value = u32::from(enabled).to_le_bytes();
    Key::create(SETTINGS_KEY, KEY_SET_VALUE)
        .context("Open or create the Faderbird preferences key")?
        .write(name, REG_DWORD, &value)
        .context("Write the Faderbird preference")
}

fn setting_value(status: WIN32_ERROR, value: u32, default: bool) -> io::Result<bool> {
    match status {
        ERROR_FILE_NOT_FOUND => Ok(default),
        status => registry_result(status).map(|()| value != 0),
    }
}

fn current_run_command() -> Result<Vec<u16>> {
    let path = std::env::current_exe().context("Find the Faderbird executable")?;
    // Resolve short names and aliases before comparing with the installer path.
    Ok(run_command(
        &path
            .canonicalize()
            .context("Resolve Faderbird installation")?,
    ))
}

fn wide_prefix(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

fn run_command(path: &Path) -> Vec<u16> {
    // Windows executable paths cannot contain literal quotes or end in a separator.
    // canonicalize uses verbatim paths. Store ordinary drive and UNC paths
    // for Windows Run and the installer's ownership check.
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.starts_with(&wide_prefix(r"\\?\UNC\")) {
        units.splice(..8, wide_prefix(r"\\"));
    } else if units.starts_with(&wide_prefix(r"\\?\")) && units.get(5) == Some(&u16::from(b':')) {
        units.drain(..4);
    }
    "\"".encode_utf16()
        .chain(units)
        .chain("\" --login\0".encode_utf16())
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum RunEntry {
    Missing,
    Owned,
    Foreign,
}

#[derive(Debug, PartialEq, Eq)]
enum RunChange {
    Keep,
    Write,
    Delete,
}

impl RunEntry {
    fn from_query(
        status: WIN32_ERROR,
        kind: u32,
        size: u32,
        buffer: &[u16],
        command: &[u16],
    ) -> io::Result<Self> {
        match status {
            ERROR_FILE_NOT_FOUND => Ok(Self::Missing),
            ERROR_MORE_DATA => Ok(Self::Foreign),
            status => {
                registry_result(status)?;
                if kind == REG_SZ
                    && size as usize == size_of_val(command)
                    && buffer.starts_with(command)
                {
                    Ok(Self::Owned)
                } else {
                    Ok(Self::Foreign)
                }
            }
        }
    }

    fn change(self, enabled: bool) -> Result<RunChange> {
        match (self, enabled) {
            (Self::Missing, true) => Ok(RunChange::Write),
            (Self::Owned, false) => Ok(RunChange::Delete),
            (Self::Foreign, true) => {
                bail!("The Faderbird sign-in entry is already used by another command")
            }
            _ => Ok(RunChange::Keep),
        }
    }
}

struct Key(HKEY);

impl Key {
    fn open_run(access: u32) -> io::Result<Option<Self>> {
        let mut key = ptr::null_mut();
        // SAFETY: RUN_KEY is nul-terminated and `key` can receive the opened handle.
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, access, &mut key) };
        match status {
            ERROR_FILE_NOT_FOUND => Ok(None),
            status => registry_result(status).map(|()| Some(Self(key))),
        }
    }

    fn create(path: *const u16, access: u32) -> io::Result<Self> {
        let mut key = ptr::null_mut();
        // SAFETY: Callers pass a static nul-terminated path and `key` can receive the handle.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path,
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                ptr::null(),
                &mut key,
                ptr::null_mut(),
            )
        };
        registry_result(status).map(|()| Self(key))
    }

    fn run_entry(&self, command: &[u16]) -> io::Result<RunEntry> {
        let mut buffer = [0u16; MAX_RUN_COMMAND + 1];
        let mut size = size_of_val(&buffer) as u32;
        let mut kind = 0;
        // SAFETY: The key is open for queries, RUN_VALUE is nul-terminated, and the output
        // buffer holds `size` bytes. The entry check uses the reported length and type.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                RUN_VALUE,
                ptr::null(),
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        RunEntry::from_query(status, kind, size, &buffer, command)
    }

    fn write(&self, name: *const u16, kind: u32, data: &[u8]) -> io::Result<()> {
        // SAFETY: Callers pass a nul-terminated name and the value data is a readable slice.
        registry_result(unsafe {
            RegSetValueExW(self.0, name, 0, kind, data.as_ptr(), data.len() as u32)
        })
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: This handle was returned by a successful registry open and is owned by `self`.
        unsafe { RegCloseKey(self.0) };
    }
}

fn registry_result(status: WIN32_ERROR) -> io::Result<()> {
    match status {
        ERROR_SUCCESS => Ok(()),
        status => Err(io::Error::from_raw_os_error(status as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[test]
    fn verbatim_paths_match_installer_spelling() {
        for (extended, normal) in [
            (
                r"\\?\C:\Program Files\Faderbird.exe",
                r"C:\Program Files\Faderbird.exe",
            ),
            (
                r"\\?\UNC\host\share\Faderbird.exe",
                r"\\host\share\Faderbird.exe",
            ),
        ] {
            assert_eq!(
                run_command(Path::new(extended)),
                run_command(Path::new(normal))
            );
        }
    }

    #[test]
    fn quotes_the_entire_path_and_only_passes_login() {
        let path = Path::new(r"C:\Users\Māia\Vox Arc (test)\Faderbird.exe");
        let expected = "\"C:\\Users\\Māia\\Vox Arc (test)\\Faderbird.exe\" --login\0";
        assert_eq!(
            run_command(path),
            expected.encode_utf16().collect::<Vec<_>>()
        );
    }

    #[test]
    fn preserves_native_path_units() {
        let mut units: Vec<_> = r"C:\Faderbird ".encode_utf16().collect();
        units.push(0xd800);
        units.extend(r"\Faderbird.exe".encode_utf16());
        let path = OsString::from_wide(&units);
        let command = run_command(Path::new(&path));
        assert_eq!(&command[1..1 + units.len()], units);
    }

    #[test]
    fn changes_only_an_owned_or_missing_entry() {
        let path = Path::new(r"C:\Apps\Faderbird.exe");
        let command = run_command(path);
        let mock_query = |status, kind, size, buffer: &[u16]| {
            RunEntry::from_query(status, kind, size as u32, buffer, &command).unwrap()
        };
        let mock_string =
            |buffer: &[u16]| mock_query(ERROR_SUCCESS, REG_SZ, size_of_val(buffer), buffer);

        assert_eq!(mock_string(&command).change(true).unwrap(), RunChange::Keep);
        assert_eq!(
            mock_string(&command).change(false).unwrap(),
            RunChange::Delete
        );
        assert_eq!(
            mock_query(ERROR_FILE_NOT_FOUND, 0, 0, &[])
                .change(true)
                .unwrap(),
            RunChange::Write
        );
        assert_eq!(
            mock_query(ERROR_FILE_NOT_FOUND, 0, 0, &[])
                .change(false)
                .unwrap(),
            RunChange::Keep
        );

        let cases = [
            mock_string(&run_command(Path::new(r"C:\Other\Faderbird.exe"))),
            mock_string(
                &"\"C:\\Apps\\Faderbird.exe\" --login --extra\0"
                    .encode_utf16()
                    .collect::<Vec<_>>(),
            ),
            mock_string(&command[..command.len() - 1]),
            mock_query(
                ERROR_SUCCESS,
                REG_DWORD,
                size_of_val(command.as_slice()),
                &command,
            ),
            mock_query(ERROR_MORE_DATA, REG_SZ, 0, &[]),
        ];
        for entry in cases {
            assert_eq!(entry, RunEntry::Foreign);
        }
        assert_eq!(RunEntry::Foreign.change(false).unwrap(), RunChange::Keep);
        assert!(RunEntry::Foreign.change(true).is_err());
        assert!(RunEntry::from_query(ERROR_ACCESS_DENIED, 0, 0, &[], &command).is_err());
    }

    #[test]
    fn close_to_tray_defaults_to_true_and_respects_an_explicit_false() {
        assert!(setting_value(ERROR_FILE_NOT_FOUND, 0, true).unwrap());
        assert!(!setting_value(ERROR_FILE_NOT_FOUND, 0, false).unwrap());
        assert!(setting_value(ERROR_SUCCESS, 1, false).unwrap());
        assert!(!setting_value(ERROR_SUCCESS, 0, true).unwrap());
        assert!(setting_value(ERROR_ACCESS_DENIED, 0, false).is_err());
    }
}
