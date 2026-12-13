//! Process loopback includes descendants. Pick the top of an app's own
//! process tree so switching playback between a helper and its parent does
//! not break capture, or offer two sends of the same audio.
use std::{
    collections::HashMap,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
};

#[derive(PartialEq)]
struct Process {
    path: Vec<u16>,
    created: u64,
}

fn process(pid: u32) -> Option<Process> {
    // SAFETY: This read-only handle is checked and owned here. Each output
    // buffer is valid for its supplied size until the corresponding call returns.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        let mut path = vec![0; 1024];
        let mut len = path.len() as u32;
        if QueryFullProcessImageNameW(handle.as_raw_handle(), 0, path.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        path.truncate(len as usize);
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        if GetProcessTimes(
            handle.as_raw_handle(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return None;
        }
        Some(Process {
            path,
            created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        })
    }
}

// Inactive Windows sessions can outlive the process that made them.
pub(super) fn player_start(pid: u32, expected: Option<&str>) -> Option<u64> {
    let app = process(pid)?;
    let path = String::from_utf16_lossy(&app.path);
    if let Some(file) = expected
        && !path.rsplit('\\').next()?.eq_ignore_ascii_case(file)
    {
        return None;
    }
    Some(app.created)
}

#[derive(Default)]
pub(super) struct ProcessTree(HashMap<u32, u32>);

impl ProcessTree {
    pub fn snapshot() -> Self {
        let mut tree = Self::default();
        // SAFETY: Only the process IDs from the initialized entry are read.
        // OwnedHandle closes the valid snapshot on every return path.
        unsafe {
            let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if handle == INVALID_HANDLE_VALUE {
                return tree;
            }
            let handle = OwnedHandle::from_raw_handle(handle);
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = Process32FirstW(handle.as_raw_handle(), &mut entry);
            while found != 0 {
                tree.0
                    .insert(entry.th32ProcessID, entry.th32ParentProcessID);
                found = Process32NextW(handle.as_raw_handle(), &mut entry);
            }
        }
        tree
    }

    pub fn root(&self, pid: u32) -> u32 {
        self.resolve(pid, process)
    }

    fn resolve(&self, mut pid: u32, inspect: impl Fn(u32) -> Option<Process>) -> u32 {
        let Some(mut child) = inspect(pid) else {
            return pid;
        };
        while let Some(&parent) = self.0.get(&pid) {
            let Some(info) = inspect(parent) else { break };
            // Windows can reuse an exited parent's ID. Never cross to a
            // newer process, launcher, or unrelated copy with the same name.
            if info.path != child.path || info.created >= child.created {
                break;
            }
            pid = parent;
            child = info;
        }
        pid
    }
}

#[test]
fn helper_sessions_share_capture_only_with_their_own_app_tree() {
    let tree = ProcessTree(HashMap::from([
        (4, 3),
        (3, 2),
        (2, 1),
        (5, 1),
        (6, 7),
        (8, 9),
    ]));
    let inspect = |pid| {
        let path = match pid {
            1 => "launcher/player.exe",
            9 => return None,
            _ => "music/player.exe",
        };
        Some(Process {
            path: path.encode_utf16().collect(),
            created: pid.into(),
        })
    };
    assert_eq!(tree.resolve(2, inspect), 2);
    assert_eq!(tree.resolve(4, inspect), 2);
    assert_eq!(tree.resolve(5, inspect), 5);
    assert_eq!(tree.resolve(6, inspect), 6);
    assert_eq!(tree.resolve(8, inspect), 8);
    assert_eq!(tree.resolve(9, inspect), 9);
}
