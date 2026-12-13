//! Process loopback includes descendants. Pick the top of an app's own
//! process tree so switching playback between a helper and its parent does
//! not break capture, or offer two sends of the same audio.
use std::{
    collections::HashMap,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetProcessTimes, OpenProcess, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
};

#[derive(PartialEq)]
struct Process {
    path: String,
    created: u64,
}

// Windows retains process metadata after exit while a handle is open.
// The signalled state belongs to the original process, even after PID reuse.
pub(super) struct Player(OwnedHandle);
impl Player {
    pub fn open(pid: u32) -> Option<Self> {
        // SAFETY: The read-only handle is checked and owned exactly once.
        unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if handle.is_null() {
                return None;
            }
            let player = Self(OwnedHandle::from_raw_handle(handle));
            player.running().then_some(player)
        }
    }

    pub fn running(&self) -> bool {
        // SAFETY: This handle stays open for the non-blocking query.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
}

fn process(pid: u32) -> Option<Process> {
    let player = Player::open(pid)?;
    let handle = &player.0;
    // SAFETY: The process handle and output buffers remain valid for both calls.
    unsafe {
        let mut path = vec![0; 1024];
        let mut len = path.len() as u32;
        if QueryFullProcessImageNameW(
            handle.as_raw_handle(),
            PROCESS_NAME_NATIVE,
            path.as_mut_ptr(),
            &mut len,
        ) == 0
        {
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
        player.running().then_some(Process {
            path: String::from_utf16(&path).ok()?,
            created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        })
    }
}

pub(super) fn player_start(pid: u32) -> Option<u64> {
    Some(process(pid)?.created)
}

// WASAPI puts the native image path between the endpoint and the session GUID.
// Compare it with the native path reported by the process handle before
// walking to a parent. Inactive sessions can outlive their original process.
fn session_path(label: &str) -> Option<&str> {
    let (_, player) = label.split_once('|')?;
    let (path, _) = player.rsplit_once('%')?;
    path.starts_with('\\').then_some(path)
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

    pub fn player(&self, pid: u32, label: &str) -> Option<(u32, u64, String)> {
        let path = session_path(label)?;
        let (root, app) = self.resolve(pid, path, process)?;
        let name = app.path.rsplit('\\').next()?.to_string();
        Some((root, app.created, name))
    }

    fn resolve(
        &self,
        mut pid: u32,
        path: &str,
        inspect: impl Fn(u32) -> Option<Process>,
    ) -> Option<(u32, Process)> {
        let mut child = inspect(pid)?;
        if !child.path.eq_ignore_ascii_case(path) {
            return None;
        }
        while let Some(&parent) = self.0.get(&pid) {
            let Some(info) = inspect(parent) else { break };
            // Windows can reuse an exited parent's ID. Never cross to a
            // newer process, launcher, or unrelated copy with the same name.
            if !info.path.eq_ignore_ascii_case(&child.path) || info.created >= child.created {
                break;
            }
            pid = parent;
            child = info;
        }
        Some((pid, child))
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
            path: path.into(),
            created: pid.into(),
        })
    };
    let root = |pid| {
        tree.resolve(pid, "music/player.exe", inspect)
            .map(|(pid, _)| pid)
    };
    assert_eq!(root(2), Some(2));
    assert_eq!(root(4), Some(2));
    assert_eq!(root(5), Some(5));
    assert_eq!(root(6), Some(6));
    assert_eq!(root(8), Some(8));
    assert_eq!(root(9), None);
    assert!(tree.resolve(2, "other/player.exe", inspect).is_none());
    assert!(tree.resolve(2, "MUSIC/PLAYER.EXE", inspect).is_some());
    assert_eq!(
        session_path(r"{endpoint}|\Device\Disk\100%\Player.exe%b{guid}"),
        Some(r"\Device\Disk\100%\Player.exe")
    );
    assert_eq!(session_path("player.exe"), None);
}

#[test]
fn a_process_kept_alive_only_by_a_handle_is_not_a_player() {
    // Keep the child handle after exit. Its path and creation time may
    // still be available even though it can no longer play audio.
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert!(player_start(child.id()).is_none());
}
