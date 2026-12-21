//! Windows notification-area integration for the primary Rune window.
//!
//! The icon belongs to the retained Rune window. Close only hides it after
//! Explorer confirms registration. Quit and updates use Rune's shutdown path.

use std::{
    cell::{Cell, RefCell},
    io::Error,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{dangling_mut, null, null_mut, without_provenance},
    rc::{Rc, Weak},
};

use anyhow::{Context, Result, ensure};
use rune::{AppHandle, WindowHandle, raw_window_handle::RawWindowHandle};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
            WAIT_TIMEOUT, WPARAM,
        },
        Security::{GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{
                CreateMutexExW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
                OpenProcess, OpenProcessToken, PROCESS_NAME_NATIVE,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
                WaitForSingleObject,
            },
        },
        UI::{
            Shell::{
                DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NIM_SETFOCUS, NIM_SETVERSION, NIN_SELECT, NINF_KEY,
                NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, RemoveWindowSubclass,
                SetWindowSubclass, Shell_NotifyIconGetRect, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AllowSetForegroundWindow, AppendMenuW, ChangeWindowMessageFilterEx,
                CreatePopupMenu, DestroyIcon, DestroyMenu, EndMenu, EnumWindows, GetCursorPos,
                GetPropW, GetSystemMetrics, GetWindowThreadProcessId, IMAGE_ICON, LoadImageW,
                MB_ICONERROR, MF_STRING, MSGFLT_ALLOW, MSGFLT_RESET, MessageBoxW,
                PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, PostMessageW, RegisterWindowMessageW,
                RemovePropW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, SetMenuDefaultItem,
                SetPropW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP,
                WM_CONTEXTMENU, WM_ENDSESSION, WM_LBUTTONUP, WM_NCDESTROY, WM_NULL,
                WM_POWERBROADCAST,
            },
        },
    },
    w,
};

const ICON_ID: u32 = 1;
const ICON_MESSAGE: u32 = WM_APP + 0x560;
const OPEN: i32 = 1;
const QUIT: i32 = 2;
const RESTORE_MESSAGE: *const u16 =
    w!("Faderbird.RestoreWindow.0E0AC65C-3DB8-4C4B-83AE-6EF96CCD3E59");
const WINDOW_MARKER: *const u16 = w!("Faderbird.MainWindow.0E0AC65C-3DB8-4C4B-83AE-6EF96CCD3E59");

thread_local! {
    // The window procedure looks up its owner on the UI thread. No Rust pointer
    // is passed to Windows or exposed in the cross-process window marker.
    static ACTIVE: RefCell<Weak<Inner>> = const { RefCell::new(Weak::new()) };
}

pub(crate) struct Tray(Rc<Inner>);

struct Inner {
    hwnd: Cell<HWND>,
    window: WindowHandle,
    quit: Box<dyn Fn()>,
    mic: RefCell<crate::microphone::SuspendHandle>,
    resume: Box<dyn Fn()>,
    taskbar_message: u32,
    restore_message: u32,
    registered: Cell<bool>,
    close_to_tray: Cell<bool>,
    hidden_by_tray: Cell<bool>,
    live: Cell<bool>,
    menu_open: Cell<bool>,
}

/// Attach on Rune's UI thread once the primary native window exists.
pub(crate) fn install(window: &WindowHandle, app: &AppHandle<crate::State>) -> Result<Tray> {
    let app = app.clone();
    let wake = app.clone();
    window
        .with_raw_handle(|raw| {
            let RawWindowHandle::Win32(raw) = raw.as_raw() else {
                anyhow::bail!("Faderbird's window has no Win32 handle");
            };
            let hwnd = raw.hwnd.get() as HWND;
            // SAFETY: Rune lends a live HWND for this callback.
            ensure!(
                unsafe { GetWindowThreadProcessId(hwnd, null_mut()) == GetCurrentThreadId() },
                "Faderbird's tray must be installed on the window thread"
            );
            ensure!(
                !ACTIVE.with(|active| active.borrow().upgrade().is_some()),
                "Faderbird's tray is already installed on this thread"
            );

            // SAFETY: The registered message names are static NUL-terminated strings.
            let (taskbar_message, restore_message) = unsafe {
                (
                    RegisterWindowMessageW(w!("TaskbarCreated")),
                    RegisterWindowMessageW(RESTORE_MESSAGE),
                )
            };
            if taskbar_message == 0 || restore_message == 0 {
                return Err(Error::last_os_error()).context("Register Faderbird window messages");
            }

            let inner = Rc::new(Inner {
                hwnd: Cell::new(hwnd),
                window: window.clone(),
                quit: Box::new(move || app.quit()),
                mic: RefCell::default(),
                resume: Box::new(move || {
                    wake.update(|s, _| s.resume_mic());
                }),
                taskbar_message,
                restore_message,
                registered: Cell::new(false),
                close_to_tray: Cell::new(false),
                hidden_by_tray: Cell::new(false),
                live: Cell::new(false),
                menu_open: Cell::new(false),
            });
            // SAFETY: This is the owning thread. The subclass needs no refdata.
            unsafe {
                ensure!(
                    SetWindowSubclass(hwnd, Some(window_proc), 0, 0) != 0,
                    "Attach the Faderbird tray callback"
                );
                ACTIVE.with(|active| *active.borrow_mut() = Rc::downgrade(&inner));
                let tray = Tray(inner);
                // The property value is a presence marker, never dereferenced.
                if SetPropW(hwnd, WINDOW_MARKER, dangling_mut()) == 0 {
                    return Err(Error::last_os_error()).context("Mark the Faderbird main window");
                }
                // Explorer and Start menu launches may run at lower integrity.
                // The restore message only shows this window and carries no pointers.
                if ChangeWindowMessageFilterEx(hwnd, restore_message, MSGFLT_ALLOW, null_mut()) == 0
                    || ChangeWindowMessageFilterEx(hwnd, ICON_MESSAGE, MSGFLT_ALLOW, null_mut())
                        == 0
                    || ChangeWindowMessageFilterEx(hwnd, taskbar_message, MSGFLT_ALLOW, null_mut())
                        == 0
                {
                    return Err(Error::last_os_error()).context("Allow Explorer tray messages");
                }
                tray.0.register();
                Ok(tray)
            }
        })
        .map_err(anyhow::Error::msg)?
}

impl Tray {
    pub(crate) fn track_mic(&self, mic: &crate::microphone::Microphone) {
        self.0.mic.replace(mic.suspend_handle());
    }

    pub(crate) fn available(&self) -> bool {
        self.0.registered.get()
    }

    pub(crate) fn set_close_to_tray(&self, enabled: bool) {
        self.0.close_to_tray.set(enabled);
        if !enabled {
            self.0.show_if_hidden();
        }
    }

    pub(crate) fn set_live(&self, live: bool) {
        if self.0.live.replace(live) != live && self.0.registered.get() {
            self.0.confirm_icon();
        }
    }

    /// Queue a Rune hide only while the notification icon is available.
    pub(crate) fn hide_on_close(&self) -> bool {
        self.0.close_to_tray.get() && self.hide_to_tray()
    }

    pub(crate) fn restore_if_hidden(&self) {
        self.0.show_if_hidden();
    }

    pub(crate) fn hide_to_tray(&self) -> bool {
        if rune::quitting() || !self.0.confirm_icon() {
            return false;
        }
        self.0.hidden_by_tray.set(true);
        self.0.window.hide();
        true
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.0.detach();
    }
}

impl Inner {
    fn register(&self) {
        let hwnd = self.hwnd.get();
        self.registered.set(false);
        // SAFETY: ID 1 is the icon embedded by build.rs. Windows copies the
        // loaded icon during Shell_NotifyIconW, and we release our copy here.
        let registered = unsafe {
            let icon = LoadImageW(
                GetModuleHandleW(null()),
                without_provenance(1), // MAKEINTRESOURCE(1)
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                0,
            );
            if icon.is_null() {
                false
            } else {
                let mut data = icon_data(hwnd, self.live.get());
                data.uFlags |= NIF_ICON | NIF_MESSAGE;
                data.hIcon = icon;
                data.uCallbackMessage = ICON_MESSAGE;
                // TaskbarCreated also arrives on a primary display DPI change.
                // Update the existing icon if the shell kept it.
                let added = Shell_NotifyIconW(NIM_ADD, &data) != 0
                    || (self.hwnd.get() == hwnd && Shell_NotifyIconW(NIM_MODIFY, &data) != 0);
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let ready = added
                    && self.hwnd.get() == hwnd
                    && Shell_NotifyIconW(NIM_SETVERSION, &data) != 0;
                DestroyIcon(icon);
                if !ready && self.hwnd.get() == hwnd {
                    Shell_NotifyIconW(NIM_DELETE, &data);
                }
                ready
            }
        };
        if self.hwnd.get() == hwnd {
            self.registered.set(registered);
            if !registered {
                self.show_if_hidden();
            }
        }
    }

    fn confirm_icon(&self) -> bool {
        if !self.registered.get() {
            return false;
        }
        // Explorer can disappear before the TaskbarCreated broadcast. Check
        // the registration as part of the close request, with no idle polling.
        let data = icon_data(self.hwnd.get(), self.live.get());
        // SAFETY: The structure and its UTF-16 tooltip remain valid for the call.
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } == 0 {
            self.registered.set(false);
            self.show_if_hidden();
        }
        self.registered.get()
    }

    fn show_if_hidden(&self) {
        if self.hidden_by_tray.replace(false) && !rune::quitting() {
            self.window.show();
        }
    }

    fn open(&self) {
        if rune::quitting() {
            return;
        }
        self.hidden_by_tray.set(false);
        self.window.open();
    }

    fn detach(&self) {
        let hwnd = self.hwnd.replace(null_mut());
        if hwnd.is_null() {
            return;
        }
        ACTIVE.with(|active| *active.borrow_mut() = Weak::new());
        self.registered.set(false);
        self.hidden_by_tray.set(false);
        // SAFETY: Tray is UI-thread-only. Detach once before the HWND dies.
        unsafe {
            RemoveWindowSubclass(hwnd, Some(window_proc), 0);
            RemovePropW(hwnd, WINDOW_MARKER);
            if self.menu_open.get() {
                EndMenu();
            }
            ChangeWindowMessageFilterEx(hwnd, ICON_MESSAGE, MSGFLT_RESET, null_mut());
            ChangeWindowMessageFilterEx(hwnd, self.taskbar_message, MSGFLT_RESET, null_mut());
            ChangeWindowMessageFilterEx(hwnd, self.restore_message, MSGFLT_RESET, null_mut());
            Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd, self.live.get()));
        }
    }

    fn context_menu(&self, hwnd: HWND) {
        if self.menu_open.replace(true) {
            return;
        }
        let command = popup_menu(hwnd);
        self.menu_open.set(false);
        if self.hwnd.get() != hwnd || rune::quitting() {
            return;
        }
        // SAFETY: The HWND survived menu tracking. Posting WM_NULL lets
        // subsequent notification menus dismiss correctly.
        unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
        match command {
            OPEN => {
                self.open();
            }
            QUIT => (self.quit)(),
            _ if self.registered.get() => {
                let data = icon_data(hwnd, self.live.get());
                // SAFETY: The still-live window owns this notification icon.
                unsafe { Shell_NotifyIconW(NIM_SETFOCUS, &data) };
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    let owner = ACTIVE.with(|active| active.borrow().upgrade());
    if let Some(inner) = owner.filter(|inner| inner.hwnd.get() == hwnd) {
        match message {
            WM_POWERBROADCAST if wparam == PBT_APMSUSPEND as usize => {
                inner.mic.borrow().suspend();
                return 1;
            }
            WM_POWERBROADCAST if wparam == PBT_APMRESUMEAUTOMATIC as usize => {
                (inner.resume)();
                return 1;
            }
            WM_ENDSESSION if wparam != 0 => inner.mic.borrow().suspend(),
            WM_NCDESTROY => inner.detach(),
            ICON_MESSAGE => {
                if inner.registered.get() && !rune::quitting() {
                    match icon_action(lparam) {
                        Some(IconAction::Open) => {
                            inner.open();
                        }
                        Some(IconAction::Menu) => inner.context_menu(hwnd),
                        None => {}
                    }
                }
                return 0;
            }
            m if m == inner.taskbar_message => {
                inner.register();
                return 0;
            }
            m if m == inner.restore_message => {
                // SAFETY: GetCurrentProcessId requires no inputs. Confirm the
                // target PID in case the HWND changed during enumeration.
                if wparam == unsafe { GetCurrentProcessId() } as usize {
                    inner.open();
                }
                return 0;
            }
            _ => {}
        }
    }
    // SAFETY: Forward the original arguments to the rest of the subclass chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[derive(Debug, PartialEq, Eq)]
enum IconAction {
    Open,
    Menu,
}

fn icon_action(notification: LPARAM) -> Option<IconAction> {
    let notification = notification as u32;
    if notification >> 16 != ICON_ID {
        return None;
    }
    const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
    match notification & 0xffff {
        WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => Some(IconAction::Open),
        WM_CONTEXTMENU => Some(IconAction::Menu),
        _ => None,
    }
}

fn icon_data(hwnd: HWND, live: bool) -> NOTIFYICONDATAW {
    let mut tip = [0; 128];
    let label = if live {
        "Faderbird — Live"
    } else {
        "Faderbird — Standby"
    };
    for (slot, ch) in tip.iter_mut().zip(label.encode_utf16()) {
        *slot = ch;
    }
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: NIF_TIP | NIF_SHOWTIP,
        szTip: tip,
        ..Default::default()
    }
}

fn popup_menu(hwnd: HWND) -> i32 {
    // SAFETY: Called from the subclass on the owning thread. The rectangle
    // and point are initialized, and the menu is destroyed on every path.
    unsafe {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        let mut rect = RECT::default();
        let mut point = POINT::default();
        if Shell_NotifyIconGetRect(&id, &mut rect) >= 0 {
            point.x = rect.left;
            point.y = rect.bottom;
        } else if GetCursorPos(&mut point) == 0 {
            return 0;
        }
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        let mut command = 0;
        if AppendMenuW(menu, MF_STRING, OPEN as usize, w!("Open Faderbird")) != 0
            && AppendMenuW(menu, MF_STRING, QUIT as usize, w!("Quit")) != 0
        {
            SetMenuDefaultItem(menu, OPEN as u32, 0);
            SetForegroundWindow(hwnd);
            command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                hwnd,
                null(),
            );
        }
        DestroyMenu(menu);
        command
    }
}

// Separate from the installer mutex. Exactly one desktop per installation,
// Windows user and interactive session may initialize the audio engine.
pub(crate) fn claim_desktop() -> Result<Option<OwnedHandle>> {
    use sha2::{Digest, Sha256};
    // SAFETY: The current process pseudo-handle is valid for the query.
    let identity = ProcessIdentity::read(unsafe { GetCurrentProcess() })
        .context("Identify Faderbird desktop")?;
    let mut hash = Sha256::new();
    hash.update(&identity.user_sid);
    for unit in &identity.image {
        hash.update(unit.to_le_bytes());
    }
    let name: Vec<u16> = format!(
        "Local\\Faderbird.Desktop.{}\0",
        hex::encode(hash.finalize())
    )
    .encode_utf16()
    .collect();
    for _ in 0..50 {
        if let Some(owner) = claim_name(&name)? {
            return Ok(Some(owner));
        }
        if restore_existing(&identity) {
            return Ok(None);
        }
        // A simultaneous cold launch may still be creating its window.
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // An unresponsive owner must never lead to a second live mixer.
    anyhow::bail!("The running Faderbird window did not respond.")
}

pub(crate) fn show_launch_error(error: &anyhow::Error) {
    let text: Vec<u16> = format!("Faderbird could not open its window. If Faderbird is already running, choose Open Faderbird from its system tray icon or retry at the same administrator level.\n\n{error:#}\0").encode_utf16().collect();
    // SAFETY: Both strings are NUL terminated and live until the dialog returns.
    unsafe {
        MessageBoxW(null_mut(), text.as_ptr(), w!("Faderbird"), MB_ICONERROR);
    }
}

fn claim_name(name: &[u16]) -> Result<Option<OwnedHandle>> {
    ensure!(name.last() == Some(&0), "Missing desktop lock terminator");
    // SAFETY: The name is NUL terminated. Each successful call acquires
    // one handle, immediately released if another process already owns it.
    unsafe {
        let handle = CreateMutexExW(null(), name.as_ptr(), 0, 0x0010_0000); // SYNCHRONIZE only
        if handle.is_null() {
            return Err(Error::last_os_error()).context("Claim Faderbird desktop");
        }
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = OwnedHandle::from_raw_handle(handle);
        Ok((!existing).then_some(handle))
    }
}

fn restore_existing(identity: &ProcessIdentity) -> bool {
    // SAFETY: The message name is static and enumeration is synchronous.
    unsafe {
        let message = RegisterWindowMessageW(RESTORE_MESSAGE);
        if message == 0 {
            return false;
        }
        let mut request = Restore {
            pid: GetCurrentProcessId(),
            identity: identity.clone(),
            message,
            queued: false,
        };
        EnumWindows(
            Some(restore_window),
            (&mut request as *mut Restore) as LPARAM,
        );
        request.queued
    }
}

struct Restore {
    pid: u32,
    identity: ProcessIdentity,
    message: u32,
    queued: bool,
}

unsafe extern "system" fn restore_window(hwnd: HWND, data: LPARAM) -> i32 {
    // SAFETY: EnumWindows calls synchronously with the request's pointer and
    // a top-level window on the caller's desktop. Keep the process handle
    // open and recheck the HWND and property before sending the request.
    unsafe {
        let request = &mut *(data as *mut Restore);
        if GetPropW(hwnd, WINDOW_MARKER).is_null() {
            return 1;
        }
        let mut pid = 0;
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == request.pid {
            return 1;
        }
        let process = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if process.is_null() {
            return 1;
        }
        let process = OwnedHandle::from_raw_handle(process);
        if ProcessIdentity::read(process.as_raw_handle()).as_ref() != Some(&request.identity)
            || WaitForSingleObject(process.as_raw_handle(), 0) != WAIT_TIMEOUT
        {
            return 1;
        }
        let mut checked_pid = 0;
        if GetWindowThreadProcessId(hwnd, &mut checked_pid) == 0
            || checked_pid != pid
            || GetPropW(hwnd, WINDOW_MARKER).is_null()
        {
            return 1;
        }

        AllowSetForegroundWindow(pid);
        // Queue restoration even if the UI is busy processing another command.
        request.queued = PostMessageW(hwnd, request.message, pid as usize, 0) != 0;
        i32::from(!request.queued)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ProcessIdentity {
    image: Vec<u16>,
    user_sid: Vec<u8>,
}

impl ProcessIdentity {
    fn read(process: HANDLE) -> Option<Self> {
        // SAFETY: Callers hold a live process handle. Each query supplies an
        // initialized output buffer, and the token handle is owned once.
        unsafe {
            let mut image = vec![0; 32_768];
            let mut length = image.len() as u32;
            if QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_NATIVE,
                image.as_mut_ptr(),
                &mut length,
            ) == 0
            {
                return None;
            }
            image.truncate(length as usize);

            let mut token = null_mut();
            if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut bytes = 0;
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes);
            if bytes == 0 {
                return None;
            }
            // Align the buffer for TOKEN_USER, which contains a pointer into
            // the returned buffer. Copy the SID before the buffer is dropped.
            let mut info = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                info.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            ) == 0
            {
                return None;
            }
            let user = (*info.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let user_sid = std::slice::from_raw_parts(user.cast(), GetLengthSid(user) as usize);
            Some(Self {
                image,
                user_sid: user_sid.to_vec(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_launches_have_one_owner_until_it_exits() {
        let name: Vec<u16> = format!("Local\\Faderbird.Test.{}\0", std::process::id())
            .encode_utf16()
            .collect();
        let barrier = std::sync::Barrier::new(2);
        let owners = std::thread::scope(|scope| {
            let launch = || {
                barrier.wait();
                claim_name(&name).unwrap()
            };
            let other = scope.spawn(launch);
            [launch(), other.join().unwrap()]
        });
        assert_eq!(owners.iter().flatten().count(), 1);
        assert!(claim_name(&name).unwrap().is_none());
        drop(owners);
        assert!(claim_name(&name).unwrap().is_some());
    }

    #[test]
    fn notification_dispatch_checks_icon_id_and_supports_keyboard() {
        let notification = |event: u32| ((ICON_ID << 16) | event) as LPARAM;
        for event in [WM_LBUTTONUP, NIN_SELECT, NIN_SELECT | NINF_KEY] {
            assert_eq!(icon_action(notification(event)), Some(IconAction::Open));
        }
        assert_eq!(
            icon_action(notification(WM_CONTEXTMENU)),
            Some(IconAction::Menu)
        );
        assert_eq!(icon_action(WM_LBUTTONUP as LPARAM), None);
        assert_eq!(icon_action(notification(WM_NULL)), None);
    }

    #[test]
    fn tooltip_contains_mix_state_and_is_nul_terminated() {
        for (live, expected) in [(false, "Faderbird — Standby"), (true, "Faderbird — Live")] {
            let tip = icon_data(null_mut(), live).szTip;
            let end = tip.iter().position(|&ch| ch == 0).unwrap();
            assert_eq!(String::from_utf16(&tip[..end]).unwrap(), expected);
        }
    }

    #[test]
    fn process_identity_checks_both_executable_and_user() {
        // SAFETY: The current process pseudo-handle stays valid for the test.
        let current = unsafe { GetCurrentProcess() };
        let identity = ProcessIdentity::read(current).unwrap();
        let mut candidate = ProcessIdentity::read(current).unwrap();
        assert!(identity == candidate);
        candidate.image.push(1);
        assert!(identity != candidate);
        candidate.image.pop();
        candidate.user_sid.push(1);
        assert!(identity != candidate);
    }
}
